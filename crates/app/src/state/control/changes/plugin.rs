//! `run-plugin`: a plugin run as the Plugins page runs it, followed until it is ready or fails.
//!
//! It is the run that page shows, with its log and its Cancel, so the window has one run at a
//! time whoever began it. The page shows the latest run only, so an operation keeps how its own
//! ended. The window stays where it is, and what was entered in the page's form stays there.
//!
//! Google Drive is never connected: access to it is allowed in the browser, by someone the
//! window has asked whether to connect it.

use std::collections::BTreeMap;

use colab_playground_core::{
    Error, ErrorKind,
    accounts::AccountId,
    backend::{PluginRunSpec, RunTarget, Runtime, RuntimeRef, run_provision},
    plugins::{
        InputKind, InputValue, Manifest, PluginInfo, ResolvedEndpoint, resolve_endpoints,
        resolve_inputs,
    },
    provision::{ProvisionEvent, ProvisionSpec},
    sessions::Accelerator,
    tunnel::TunnelInfo,
    vm::{RunStatus, run_log},
};
use gpui::Context;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{Kind, NewRuntime, OUTPUT_KEPT, Operation, Refusal, TargetRuntime};
use crate::{
    control::{Code, OperationState, RunPluginArgs, Secret, check_run_target},
    i18n::keys,
    state::{
        AppState, Load, PluginRun, RunPhase, control::input_value, endpoint_url, local_url,
        runtime_label,
    },
};

/// What an operation that runs a plugin keeps.
pub(super) struct Run {
    plugin: String,
    /// The plugin's name in the window.
    label: String,
    on: On,
    /// What it serves once it is ready.
    endpoints: Vec<ResolvedEndpoint>,
    /// The ports of `endpoints` that it serves by now, as far as the app can tell.
    serves: Vec<u16>,
    /// What there was to follow when its run ended. Until then the window has it.
    ended: Option<Box<Followed>>,
}

/// The runtime a plugin runs on.
enum On {
    /// One started for it.
    New {
        name: String,
        accelerator: Accelerator,
        high_mem: bool,
    },
    Listed {
        target: RuntimeRef,
        label: String,
    },
}

impl On {
    fn label(&self) -> &str {
        match self {
            On::New { name, .. } => name,
            On::Listed { label, .. } => label,
        }
    }

    fn session(&self) -> Option<&str> {
        match self {
            On::New { name, .. } => Some(name),
            On::Listed { target, .. } => target.name.as_deref(),
        }
    }
}

/// [`On`] before anything is done.
enum Wanted<'a> {
    New(ProvisionSpec),
    /// With its session name.
    Listed(&'a Runtime, String),
}

/// How a run is going, as the window shows it.
#[derive(Clone, Default)]
struct Followed {
    progress: Vec<ProvisionEvent>,
    status: Option<RunStatus>,
    log: String,
    log_file: Option<String>,
}

impl Followed {
    fn of(run: &PluginRun) -> Self {
        Followed {
            progress: run.provision.events.clone(),
            status: run.status.clone(),
            log: run.log.end(OUTPUT_KEPT),
            log_file: run.run_id.as_deref().map(run_log),
        }
    }
}

#[derive(Serialize)]
pub(super) struct RunAnswer<'a> {
    plugin: &'a str,
    /// The runtime it was asked to run on; `null` when one is started for it.
    runtime: Option<TargetRuntime<'a>>,
    new_runtime: Option<NewRuntime<'a>>,
    /// The new runtime's start.
    progress: Vec<ProvisionEvent>,
    /// What the plugin last reported; `null` until it has.
    status: Option<RunStatus>,
    /// The end of the log.
    log: String,
    /// All of the log, a file on the runtime; `null` until the plugin's script runs.
    log_file: Option<String>,
    endpoints: Vec<EndpointAnswer<'a>>,
}

#[derive(Serialize)]
struct EndpointAnswer<'a> {
    id: &'a str,
    kind: &'a str,
    label: &'a str,
    remote_port: u16,
    /// Where it answers on this computer while `forward` is up.
    url: String,
    /// `null` until the plugin is ready and the forward is open, and once it is closed or leads
    /// to what took the plugin's place.
    forward: Option<&'a TunnelInfo>,
}

fn invalid_input(manifest: &Manifest, id: &str, why: &str) -> Refusal {
    Refusal::new(
        Code::InvalidInput,
        format!("input {id} of {}: {why}", manifest.id),
    )
}

/// Core's refusal of an input. Never the value that was given: it can be a secret that was meant
/// for another input.
fn input_refusal(manifest: &Manifest, error: &Error) -> Refusal {
    let Some(id) = error.param("field") else {
        return Refusal::new(Code::InvalidInput, error.to_string());
    };
    let more = match manifest.input(id) {
        Some(input) if input.kind == InputKind::Secret => format!(
            "; it is a secret, which `ctl run-plugin --secret {id}` reads from standard input \
             and the window's form asks for"
        ),
        Some(input) if !input.options.is_empty() => format!(": {}", input.options.join(", ")),
        _ => String::new(),
    };
    invalid_input(manifest, id, &format!("{}{more}", error.detail))
}

/// The inputs as the run form passes them on: without the spaces around them, of the type the
/// plugin declares, and a blank one left at its default.
fn typed_inputs(
    manifest: &Manifest,
    given: BTreeMap<String, String>,
    secrets: BTreeMap<String, Secret>,
) -> Result<BTreeMap<String, InputValue>, Refusal> {
    let kind_of = |id: &str| {
        manifest.input(id).map(|input| input.kind).ok_or_else(|| {
            let ids: Vec<&str> = manifest.inputs.iter().map(|i| i.id.as_str()).collect();
            Refusal::new(
                Code::InvalidInput,
                format!(
                    "{} has no input {id:?}; it has {}",
                    manifest.id,
                    ids.join(", ")
                ),
            )
        })
    };
    let mut inputs = BTreeMap::new();
    for (id, text) in given {
        let kind = kind_of(&id)?;
        let text = text.trim();
        let value = match kind {
            InputKind::Secret => {
                return Err(invalid_input(
                    manifest,
                    &id,
                    &format!(
                        "it is a secret, which is never an argument: `ctl run-plugin --secret \
                         {id}` reads it from standard input, and the window's form asks for it"
                    ),
                ));
            }
            _ if text.is_empty() => continue,
            InputKind::Number => InputValue::Number(
                text.parse()
                    .map_err(|_| invalid_input(manifest, &id, "not a number"))?,
            ),
            InputKind::Bool => InputValue::Bool(
                text.parse()
                    .map_err(|_| invalid_input(manifest, &id, "not true or false"))?,
            ),
            InputKind::Text | InputKind::Select | InputKind::HfModel => {
                InputValue::Text(text.to_owned())
            }
        };
        inputs.insert(id, value);
    }
    for (id, secret) in secrets {
        if kind_of(&id)? != InputKind::Secret {
            return Err(invalid_input(
                manifest,
                &id,
                "not a secret; give it with --input",
            ));
        }
        inputs.insert(id, InputValue::Text(secret.into_value()));
    }
    Ok(inputs)
}

impl AppState {
    /// `run-plugin`: runs a plugin on a new runtime of the active account, started as the run
    /// form would, or on one that runs there.
    pub(in crate::state::control) fn control_run_plugin(
        &mut self,
        args: RunPluginArgs,
        cx: &mut Context<Self>,
    ) -> Result<Value, Refusal> {
        check_run_target(&args, ["--runtime", "--hardware", "--name", "--account"])
            .map_err(|e| Refusal::new(Code::InvalidRequest, e.to_string()))?;
        let (account, email) = self.active_account()?;
        let info = self.plugin_to_run(&args.plugin)?.clone();
        let manifest = &info.manifest;
        let secrets: Vec<String> = args.secrets.keys().cloned().collect();
        let inputs = typed_inputs(manifest, args.inputs, args.secrets)?;
        // Checked here, so a preview says what the run would be refused for; core checks again.
        let resolved =
            resolve_inputs(manifest, &inputs).map_err(|e| input_refusal(manifest, &e))?;
        let endpoints = resolve_endpoints(manifest, &resolved.values)
            .map_err(|e| input_refusal(manifest, &e))?;
        self.plugin_running_refusal()?;
        let wanted = match &args.runtime {
            Some(wanted) => {
                let runtime = self.runtime_on_active_account(wanted, args.account.as_deref())?;
                // Those the run form offers.
                let Some(session) = runtime.id.name.clone().filter(|_| runtime.managed) else {
                    return Refusal::err(
                        Code::NotManaged,
                        format!(
                            "{} was not started by this app, which runs plugins only on runtimes \
                             that it started",
                            runtime_label(runtime)
                        ),
                    );
                };
                Wanted::Listed(runtime, session)
            }
            None => {
                self.session_limit_refusal()?;
                let name = args
                    .name
                    .unwrap_or_else(|| self.suggested_name(&manifest.id));
                let mut spec = run_provision(manifest, self.defaults(), name);
                if let Some(accelerator) = args.accelerator {
                    spec.accelerator = accelerator;
                    // As the form does: a GPU memory minimum belongs to GPUs only.
                    if !accelerator.is_gpu() {
                        spec.min_vram_mib = None;
                    }
                }
                self.new_runtime_refusal(&spec)?;
                Wanted::New(spec)
            }
        };
        let session = match &wanted {
            Wanted::New(spec) => &spec.name,
            Wanted::Listed(_, session) => session,
        };
        self.endpoints_refusal(manifest, &endpoints, &account, session)?;
        if !args.yes {
            let inputs: Map<String, Value> = manifest
                .inputs
                .iter()
                .filter(|input| input.kind != InputKind::Secret)
                .map(|input| {
                    let value = resolved.values.get(&input.id);
                    (input.id.clone(), value.map_or(Value::Null, input_value))
                })
                .collect();
            let (runtime, new_runtime) = match &wanted {
                Wanted::New(spec) => (
                    None,
                    Some(self.start_preview(&account, email.as_deref(), spec)),
                ),
                Wanted::Listed(runtime, _) => (Some(self.runtime_answer(runtime)), None),
            };
            let on = Some((&account, session.as_str()));
            let served: Vec<EndpointAnswer<'_>> = endpoints
                .iter()
                .map(|endpoint| self.endpoint_answer(endpoint, on, false))
                .collect();
            return Ok(self.reply_preview(json!({
                "plugin": { "id": &manifest.id, "name": self.plugin_name(&info) },
                "inputs": inputs,
                // Those that were given, never their values.
                "secrets": secrets,
                "sends_saved_hf_token": self.sends_hf_token(&info),
                "runtime": runtime,
                "new_runtime": new_runtime,
                "endpoints": served,
                "stops_runtime_on_failure": new_runtime.is_some(),
            })));
        }
        let (target, on) = match wanted {
            Wanted::New(spec) => {
                let on = On::New {
                    name: spec.name.clone(),
                    accelerator: spec.accelerator,
                    high_mem: spec.high_mem && spec.accelerator.supports_high_mem(),
                };
                (RunTarget::Provision(spec), on)
            }
            Wanted::Listed(runtime, session) => {
                let on = On::Listed {
                    target: runtime.id.clone(),
                    label: runtime_label(runtime),
                };
                (RunTarget::Existing { name: session }, on)
            }
        };
        if matches!(on, On::New { .. }) {
            self.operations.suggested.remove(&manifest.id);
        }
        let plugin = manifest.id.clone();
        let label = self.plugin_name(&info);
        let runtime = on.label().to_owned();
        let id = self.begin_operation(
            Some(account),
            email,
            Kind::RunPlugin(Run {
                plugin: plugin.clone(),
                label: label.clone(),
                on,
                endpoints,
                serves: Vec::new(),
                ended: None,
            }),
        );
        log::info!("control: running plugin {plugin} on {runtime} as operation {id}");
        let spec = PluginRunSpec {
            plugin,
            inputs,
            target,
            stop_on_failure: true,
            drive: false,
        };
        self.begin_run(spec, Some(id.clone()), cx);
        self.toast_from_command_line(
            keys::CTL_RUNNING_PLUGIN_TOAST,
            &[("plugin", &label), ("name", &runtime)],
            cx,
        );
        self.operation_reply(&id)
    }

    /// `cancel` of an operation that runs a plugin, as Cancel on the Plugins page: a runtime
    /// started for it is stopped too.
    pub(super) fn control_cancel_run(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<Value, Refusal> {
        // While its operation runs, the one run of the app is its own. A second cancel changes
        // nothing.
        if let Some(Operation {
            kind: Kind::RunPlugin(run),
            ..
        }) = self.operations.find(id)
            && !self.is_cancelling_run()
        {
            let label = run.label.clone();
            log::info!("control: cancelling operation {id}");
            self.cancel_run(cx);
            self.toast_from_command_line(
                keys::CTL_CANCELLING_PLUGIN_TOAST,
                &[("plugin", &label)],
                cx,
            );
        }
        self.operation_reply(id)
    }

    fn plugin_to_run(&self, id: &str) -> Result<&PluginInfo, Refusal> {
        let list = match self.plugins() {
            Load::Ready(list) => list,
            Load::Failed(error) => {
                return Refusal::err(
                    Code::NotReady,
                    format!("the plugins could not be loaded: {error}"),
                );
            }
            Load::Idle | Load::Loading => {
                return Refusal::err(Code::NotReady, "the plugins are not loaded yet");
            }
        };
        let info = list
            .iter()
            .find(|info| info.manifest.id == id)
            .ok_or_else(|| {
                Refusal::new(
                    Code::NoSuchPlugin,
                    format!(
                        "no installed plugin has the id {id:?}; `plugins` lists them, and one is \
                         installed in the window"
                    ),
                )
            })?;
        if !info.enabled {
            return Refusal::err(
                Code::PluginDisabled,
                format!("{id} is disabled; it is enabled on the window's Plugins page"),
            );
        }
        Ok(info)
    }

    fn plugin_running_refusal(&self) -> Result<(), Refusal> {
        if !self.is_running_plugin() {
            return Ok(());
        }
        let from = match self.plugin_run().and_then(|run| run.operation.as_deref()) {
            Some(id) => format!("operation {id}"),
            None => "the window".to_owned(),
        };
        Refusal::err(
            Code::PluginRunning,
            format!(
                "a plugin runs already, begun by {from}, and the app runs one at a time; ask \
                 again once it is ready or has ended, or cancel it there"
            ),
        )
    }

    /// A run forwards what it serves to the same ports here, unless a forward to it is open
    /// already. A port that is taken would leave the plugin running, and billing, out of reach.
    fn endpoints_refusal(
        &self,
        manifest: &Manifest,
        endpoints: &[ResolvedEndpoint],
        account: &AccountId,
        session: &str,
    ) -> Result<(), Refusal> {
        for endpoint in endpoints {
            let port = endpoint.remote_port;
            if self.forward_to(account, session, port).is_some() {
                continue;
            }
            let Some(taken) = self.forward_on(port) else {
                continue;
            };
            let input = manifest
                .endpoints
                .iter()
                .find(|declared| declared.id == endpoint.id)
                .and_then(|declared| declared.port_input.as_deref())
                .map(|input| format!(", or give the input {input} another port"))
                .unwrap_or_default();
            return Refusal::err(
                Code::PortInUse,
                format!(
                    "{} forwards port {} of {} already, and {} would be reached there; close \
                     that forward first (close-forward {port}){input}",
                    local_url(&taken.spec),
                    taken.spec.remote_port,
                    taken.spec.session,
                    manifest.id
                ),
            );
        }
        Ok(())
    }

    /// Whether a run of the plugin gets the Hugging Face token saved in the window; `None` while
    /// it is not known whether one is saved.
    fn sends_hf_token(&self, info: &PluginInfo) -> Option<bool> {
        if AppState::wants_hf_token(info) {
            self.hf_token().ready().copied()
        } else {
            Some(false)
        }
    }

    /// `on`: the account and session where the plugin serves it, or will. `ready`: it does by
    /// now.
    fn endpoint_answer<'a>(
        &'a self,
        endpoint: &'a ResolvedEndpoint,
        on: Option<(&AccountId, &str)>,
        ready: bool,
    ) -> EndpointAnswer<'a> {
        let forward = on
            .and_then(|(account, session)| self.forward_to(account, session, endpoint.remote_port));
        EndpointAnswer {
            id: &endpoint.id,
            kind: &endpoint.kind,
            label: self.localized(&endpoint.label).unwrap_or(&endpoint.id),
            remote_port: endpoint.remote_port,
            url: endpoint_url(endpoint, forward),
            forward: forward.filter(|_| ready),
        }
    }

    pub(super) fn run_answer<'a>(
        &'a self,
        operation: &'a Operation,
        run: &'a Run,
    ) -> RunAnswer<'a> {
        let followed = match &run.ended {
            Some(ended) => Followed::clone(ended),
            None => self
                .plugin_run()
                .filter(|shown| shown.operation.as_ref() == Some(&operation.id))
                .map(Followed::of)
                .unwrap_or_default(),
        };
        let on = operation.account.as_ref().zip(run.on.session());
        let (runtime, new_runtime) = match &run.on {
            On::New {
                name,
                accelerator,
                high_mem,
            } => (
                None,
                Some(NewRuntime {
                    name,
                    accelerator: *accelerator,
                    high_mem: *high_mem,
                }),
            ),
            On::Listed { target, label } => (Some(TargetRuntime { id: target, label }), None),
        };
        RunAnswer {
            plugin: &run.plugin,
            runtime,
            new_runtime,
            progress: followed.progress,
            status: followed.status,
            log: followed.log,
            log_file: followed.log_file,
            endpoints: run
                .endpoints
                .iter()
                .map(|endpoint| {
                    let ready = run.serves.contains(&endpoint.remote_port);
                    let on = on.filter(|_| ready || operation.state == OperationState::Running);
                    self.endpoint_answer(endpoint, on, ready)
                })
                .collect(),
        }
    }

    /// Something else answers on `ports` of `session` by now, or on all of them (`None`) when
    /// the runtime is a new one: the forwards there no longer lead to what earlier runs served.
    pub(in crate::state) fn earlier_runs_replaced(
        &mut self,
        account: &AccountId,
        session: &str,
        ports: Option<&[u16]>,
    ) {
        for operation in &mut self.operations.list {
            if operation.account.as_ref() == Some(account)
                && let Kind::RunPlugin(run) = &mut operation.kind
                && run.on.session() == Some(session)
            {
                run.serves
                    .retain(|port| ports.is_some_and(|taken| !taken.contains(port)));
            }
        }
    }

    /// The run the window shows has ended: the operation that follows it, if one does, ends as
    /// it did.
    pub(in crate::state) fn operation_run_ended(&mut self) {
        let Some(run) = self.plugin_run() else {
            return;
        };
        let Some(id) = run.operation.clone() else {
            return;
        };
        let result = match &run.phase {
            RunPhase::Running => return,
            RunPhase::Ready(_) => Ok(()),
            RunPhase::Cancelled => Err(Error::new(ErrorKind::Cancelled)),
            RunPhase::Failed(error) => Err(error.clone()),
        };
        let followed = Followed::of(run);
        if let Some(Operation {
            kind: Kind::RunPlugin(run),
            ..
        }) = self.operations.find_mut(&id)
        {
            run.ended = Some(Box::new(followed));
            if result.is_ok() {
                run.serves = run.endpoints.iter().map(|e| e.remote_port).collect();
            }
        }
        self.operation_ended(&id, result.as_ref().map(|()| None));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use colab_playground_core::plugins::{InputValue, Manifest, resolve_inputs};

    use super::{Refusal, input_refusal, typed_inputs};
    use crate::control::{Code, Secret};

    const PLUGIN: &str = r#"
api = 1
id = "demo"
version = "1"
name = { en = "Demo" }
run = { script = "run.py" }
inputs = [
  { id = "prompt", type = "text", default = "hello" },
  { id = "steps", type = "number", min = 1, max = 50 },
  { id = "fast", type = "bool" },
  { id = "size", type = "select", options = ["small", "large"], default = "small" },
  { id = "model", type = "hf-model" },
  { id = "key", type = "secret", required = true },
]
"#;

    fn manifest() -> Manifest {
        Manifest::parse(PLUGIN).expect("a plugin")
    }

    fn inputs(
        given: &[(&str, &str)],
        secrets: &[(&str, &str)],
    ) -> Result<BTreeMap<String, InputValue>, Refusal> {
        typed_inputs(
            &manifest(),
            given
                .iter()
                .map(|(id, text)| ((*id).to_owned(), (*text).to_owned()))
                .collect(),
            secrets
                .iter()
                .map(|(id, text)| ((*id).to_owned(), Secret::new(*text)))
                .collect(),
        )
    }

    fn refused(given: &[(&str, &str)], secrets: &[(&str, &str)]) -> String {
        let refusal = match inputs(given, secrets) {
            Err(refusal) => refusal,
            Ok(inputs) => {
                let manifest = manifest();
                let error = resolve_inputs(&manifest, &inputs).expect_err("refused");
                input_refusal(&manifest, &error)
            }
        };
        assert_eq!(refusal.code, Code::InvalidInput);
        refusal.message
    }

    #[test]
    fn inputs_get_the_type_the_plugin_declares() {
        let typed = inputs(
            &[
                ("prompt", "  "),
                ("steps", " 20 "),
                ("fast", "false"),
                ("size", "large"),
                ("model", "owner/name"),
            ],
            &[("key", "sk-1")],
        )
        .unwrap_or_else(|refusal| panic!("{}", refusal.message));
        assert!(
            !typed.contains_key("prompt"),
            "a blank one is left at its default, as in the form"
        );
        assert_eq!(typed["steps"], InputValue::Number(20.0));
        assert_eq!(typed["fast"], InputValue::Bool(false));
        assert_eq!(typed["size"], InputValue::Text("large".into()));
        assert_eq!(typed["key"], InputValue::Text("sk-1".into()));
        let resolved = resolve_inputs(&manifest(), &typed).expect("a run takes them");
        assert_eq!(resolved.values["prompt"], InputValue::Text("hello".into()));
    }

    #[test]
    fn an_input_the_plugin_does_not_take_is_refused_without_its_value() {
        let key = &[("key", "sk-1")];
        for (given, secrets, says) in [
            (
                vec![("colour", "red")],
                key.to_vec(),
                "has no input \"colour\"",
            ),
            (
                vec![("steps", "many")],
                key.to_vec(),
                "input steps of demo: not a number",
            ),
            (
                vec![("steps", "99")],
                key.to_vec(),
                "input steps of demo: out of range",
            ),
            (
                vec![("steps", "NaN")],
                key.to_vec(),
                "input steps of demo: out of range",
            ),
            (vec![("fast", "maybe")], key.to_vec(), "not true or false"),
            (vec![("size", "huge")], key.to_vec(), "small, large"),
            (
                vec![("model", "qwen3")],
                key.to_vec(),
                "expected owner/name",
            ),
            (
                vec![],
                vec![],
                "input key of demo: required; it is a secret",
            ),
            (vec![("key", "sk-1")], vec![], "never an argument"),
            (vec![], vec![("prompt", "sk-1")], "not a secret"),
            (vec![], vec![("colour", "sk-1")], "has no input"),
        ] {
            let message = refused(&given, &secrets);
            assert!(message.contains(says), "{given:?}: {message}");
            for (_, value) in given.iter().chain(&secrets) {
                assert!(
                    !message.contains(value),
                    "a value can be a secret, and a refusal is logged: {message}"
                );
            }
        }
    }
}
