//! `ctl plugins` and `ctl run-plugin`: a plugin run as the Plugins page runs it, followed until
//! it is ready or fails.
//!
//! A backend call runs to its end at the next settle, so a run is seen before its first step by
//! asking before settling.

use colab_playground::{
    control::{Code, Command, RunPluginArgs, Secret},
    i18n::{self, keys},
    route::Route,
    state::{PluginView, RunPhase},
    ui::pages::{overview::deploy_selector, plugins::ENDPOINT_SELECTOR},
};
use colab_playground_core::{
    CancelToken,
    backend::Backend,
    mock::{MockFailures, MockScenario, UNLOADABLE_PLUGIN},
    sessions::Accelerator,
};
use ely_gpui_component::primitives::Severity;
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::{
    control::{
        ALLOWED, CHANGES_ALLOWED, ask, cancel, close_forward, data, followed, forward, operation,
        refusal, start, stop,
    },
    support::{ConfigDir, Options, TestApp},
};

const PLUGIN: &str = "llama-cpp";
const REPO: &str = "unsloth/Qwen3-0.6B-GGUF";
const API_KEY: &str = "sk-only-for-the-runtime";

fn options(settings: &str, scenario: MockScenario) -> Options {
    Options {
        config: ConfigDir::TempWith(settings.into()),
        ..Options::scenario(scenario)
    }
}

/// A run of llama.cpp with the one input it needs.
fn llama(yes: bool) -> RunPluginArgs {
    RunPluginArgs {
        plugin: PLUGIN.into(),
        inputs: [("repo".to_owned(), REPO.to_owned())].into(),
        yes,
        ..RunPluginArgs::default()
    }
}

fn on(runtime: &str, yes: bool) -> RunPluginArgs {
    RunPluginArgs {
        runtime: Some(runtime.into()),
        ..llama(yes)
    }
}

fn with_input(mut args: RunPluginArgs, id: &str, value: &str) -> RunPluginArgs {
    args.inputs.insert(id.into(), value.into());
    args
}

fn run(app: &mut TestApp<'_>, args: RunPluginArgs) -> (Value, String) {
    followed(ask(app, Command::RunPlugin(args)))
}

fn preview(app: &mut TestApp<'_>, args: RunPluginArgs) -> Value {
    data(ask(app, Command::RunPlugin(args)))["preview"].clone()
}

fn refused(app: &mut TestApp<'_>, args: RunPluginArgs) -> Code {
    refusal(ask(app, Command::RunPlugin(args)))
}

fn now(app: &mut TestApp<'_>, id: &str) -> Value {
    followed(ask(app, operation(id))).0
}

fn activity(app: &mut TestApp<'_>) -> Value {
    data(ask(app, Command::Status))["activity"].clone()
}

fn runtimes_left(app: &TestApp<'_>) -> Vec<Option<String>> {
    app.mock
        .runtimes(&CancelToken::new())
        .expect("listing")
        .runtimes
        .into_iter()
        .map(|runtime| runtime.id.name)
        .collect()
}

#[gpui::test]
fn the_plugins_are_listed_with_what_they_take(cx: &mut TestAppContext) {
    let mut app = TestApp::with(
        cx,
        options(ALLOWED, MockScenario::demo()).fail(|f| f.plugin_unloadable = true),
    );
    let answer = data(ask(&mut app, Command::Plugins));
    assert_eq!(answer["state"], "ready", "{answer}");
    assert_eq!(answer["refreshing"], false);
    assert!(answer["now"].is_u64());
    assert_eq!(answer["failed"][0]["folder"], UNLOADABLE_PLUGIN);
    assert!(answer["failed"][0]["error"]["kind"].is_string());

    let plugins = answer["plugins"].as_array().expect("a list");
    let llama = plugins
        .iter()
        .find(|plugin| plugin["id"] == PLUGIN)
        .expect("the bundled plugin");
    assert_eq!(llama["name"], app_name(&mut app).as_str());
    assert_eq!(llama["enabled"], true);
    assert_eq!(llama["bundled"], true);
    assert_eq!(llama["hardware"]["accelerator"], "A100");
    assert_eq!(llama["needs"], json!(["hf_token"]));
    assert_eq!(llama["endpoints"][0]["port_input"], "port");
    assert_eq!(llama["endpoints"][0].get("port"), Some(&Value::Null));
    assert!(
        llama["stages"]
            .as_array()
            .is_some_and(|stages| stages.iter().any(|stage| stage["id"] == "download"))
    );
    let input = |id: &str| {
        llama["inputs"]
            .as_array()
            .expect("a list")
            .iter()
            .find(|input| input["id"] == id)
            .unwrap_or_else(|| panic!("no input {id}"))
    };
    assert_eq!(input("repo")["type"], "hf-model");
    assert_eq!(input("repo")["required"], true);
    assert_eq!(input("port")["type"], "number");
    assert_eq!(input("port")["default"], json!(8000), "not 8000.0");
    assert_eq!(input("api_key")["type"], "secret");
    assert_eq!(input("api_key").get("default"), Some(&Value::Null));
    assert!(
        input("quant")["options"]
            .as_array()
            .is_some_and(|options| options.contains(&json!("auto")))
    );
}

fn app_name(app: &mut TestApp<'_>) -> String {
    app.read(|state, _| state.plugin_name(state.plugin(PLUGIN).expect("the bundled plugin")))
}

#[gpui::test]
fn a_preview_says_what_would_run_and_runs_nothing(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(CHANGES_ALLOWED, MockScenario::single()));
    let mut args = with_input(llama(false), "port", "8001");
    args.secrets.insert("api_key".into(), Secret::new(API_KEY));
    let shown = preview(&mut app, args.clone());
    assert_eq!(shown["plugin"]["id"], PLUGIN);
    assert_eq!(shown["inputs"]["repo"], REPO);
    assert_eq!(shown["inputs"]["port"], json!(8001));
    assert_eq!(shown["inputs"]["quant"], "auto", "its default");
    assert_eq!(
        shown["inputs"].get("alias"),
        Some(&Value::Null),
        "left out and without a default"
    );
    assert_eq!(shown["inputs"].get("api_key"), None);
    assert_eq!(shown["secrets"], json!(["api_key"]));
    assert!(!shown.to_string().contains(API_KEY));
    assert_eq!(shown["sends_saved_hf_token"], false, "none is saved");
    assert_eq!(shown["runtime"], Value::Null);
    let new = &shown["new_runtime"];
    assert_eq!(new["accelerator"], "A100", "what the plugin asks for");
    assert_eq!(new["account"]["email"], "ada@example.com");
    assert!(new["estimated_rates"].is_array());
    assert!(new["policy"].is_object());
    assert_eq!(new["session_limit"]["allows"], true);
    assert_eq!(shown["endpoints"][0]["url"], "http://localhost:8001/v1");
    assert_eq!(shown["endpoints"][0]["forward"], Value::Null);
    assert_eq!(shown["stops_runtime_on_failure"], true);

    app.settle();
    assert!(runtimes_left(&app).is_empty());
    assert!(app.toasts().is_empty());
    assert!(app.read(|state, _| state.plugin_run().is_none()));

    // The run that follows starts under the name the preview showed.
    let name = new["name"].as_str().expect("a name").to_owned();
    assert!(name.starts_with(PLUGIN), "{name}");
    let (running, _) = run(&mut app, RunPluginArgs { yes: true, ..args });
    assert_eq!(running["new_runtime"]["name"], name.as_str());

    app.settle();
    let cpu = RunPluginArgs {
        accelerator: Some(Accelerator::None),
        name: Some("mine".into()),
        ..llama(false)
    };
    let shown = preview(&mut app, cpu);
    assert_eq!(shown["new_runtime"]["name"], "mine");
    assert_eq!(shown["new_runtime"]["min_vram_mib"], Value::Null);
}

#[gpui::test]
fn a_plugin_runs_on_a_new_runtime_until_it_is_ready(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(CHANGES_ALLOWED, MockScenario::single()));
    // The form holds what someone entered, and the window shows it.
    app.click(&deploy_selector(PLUGIN));
    app.fill(
        |inputs| inputs.field("repo").expect("the model field"),
        "someone/else",
    );
    let form = app.read(|state, _| state.run_form().cloned());

    let mut args = llama(true);
    args.secrets.insert("api_key".into(), Secret::new(API_KEY));
    args.name = Some("chat".into());
    let (running, id) = run(&mut app, args);
    assert_eq!(running["kind"], "run_plugin");
    assert_eq!(running["state"], "running");
    assert_eq!(running["cancelling"], false);
    assert_eq!(running["plugin"], PLUGIN);
    assert_eq!(running["account"]["email"], "ada@example.com");
    assert_eq!(running["runtime"], Value::Null);
    assert_eq!(running["new_runtime"]["name"], "chat");
    assert_eq!(running["new_runtime"]["accelerator"], "A100");
    assert_eq!(running["log"], "");
    assert_eq!(
        running["log_file"],
        Value::Null,
        "its script does not run yet"
    );
    assert_eq!(running["endpoints"][0]["forward"], Value::Null);
    let plugin = app_name(&mut app);
    let notice = app.cx.update(|_, cx| {
        i18n::tr_args(
            cx,
            keys::CTL_RUNNING_PLUGIN_TOAST,
            &[("plugin", &plugin), ("name", "chat")],
        )
    });
    assert!(app.toasts().contains(&notice), "{:?}", app.toasts());
    assert_eq!(activity(&mut app), json!(["deploying"]));
    assert_eq!(
        refused(&mut app, llama(false)),
        Code::PluginRunning,
        "the app runs one at a time"
    );

    app.settle();
    let ready = now(&mut app, &id);
    assert_eq!(ready["state"], "succeeded", "{ready}");
    assert_eq!(ready["error"], Value::Null);
    assert!(ready["ended_at"].is_u64());
    assert!(
        ready["progress"]
            .as_array()
            .is_some_and(|steps| steps.iter().any(|step| step["event"] == "ready")),
        "{ready}"
    );
    assert_eq!(ready["status"]["state"], "ready");
    assert!(ready["status"]["outputs"]["model_id"].is_string());
    let log = ready["log"].as_str().expect("its log");
    assert!(log.contains("[mock] download: working\n"), "{log}");
    let file = ready["log_file"].as_str().expect("its log file");
    assert!(
        file.starts_with("/root/.colab-playground/runs/llama-cpp-") && file.ends_with("/run.log"),
        "{file}"
    );
    let endpoint = &ready["endpoints"][0];
    assert_eq!(endpoint["id"], "api");
    assert_eq!(endpoint["kind"], "openai");
    assert_eq!(endpoint["url"], "http://localhost:8000/v1");
    assert_eq!(endpoint["forward"]["state"]["state"], "up", "{endpoint}");
    assert!(!ready.to_string().contains(API_KEY));
    assert_eq!(runtimes_left(&app), [Some("chat".to_owned())]);
    assert_eq!(activity(&mut app), json!([]));

    // The window shows the run, and what was entered is still there.
    assert_eq!(app.read(|state, _| state.plugin_view()), PluginView::Form);
    assert_eq!(app.read(|state, _| state.run_form().cloned()), form);
    app.update(|state, cx| state.show_plugin_run(cx));
    assert!(app.shown(&format!("{ENDPOINT_SELECTOR} api")));

    // Another run there is reached by the forward the first one opened. The first keeps its log.
    let (_, second) = run(&mut app, on("chat", true));
    app.settle();
    let again = now(&mut app, &second);
    assert_eq!(again["state"], "succeeded", "{again}");
    assert_eq!(again["new_runtime"], Value::Null);
    assert_eq!(again["runtime"]["label"], "chat");
    assert_eq!(again["progress"], json!([]), "nothing was started for it");
    assert_eq!(again["endpoints"][0]["forward"]["state"]["state"], "up");
    assert_eq!(app.read(|state, _| state.tunnels().count()), 1);
    assert!(
        app.toasts_with_severity()
            .iter()
            .all(|(_, severity)| *severity != Some(Severity::Danger)),
        "the port is not in the way: {:?}",
        app.toasts()
    );
    let first = now(&mut app, &id);
    assert_eq!(first["log"], log);
    assert_eq!(first["log_file"], file);
    assert_ne!(again["log_file"], first["log_file"]);
    assert_eq!(
        first["endpoints"][0]["forward"],
        Value::Null,
        "it leads to the second run by now"
    );
}

#[gpui::test]
fn a_forward_on_another_port_serves_the_run(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(CHANGES_ALLOWED, MockScenario::single()));
    assert!(ask(&mut app, start(None, Some("chat"), true)).ok);
    app.settle();
    assert!(ask(&mut app, forward("chat", Some(8000), Some(9000), true)).ok);
    app.settle();

    let shown = preview(&mut app, on("chat", false));
    assert_eq!(shown["endpoints"][0]["url"], "http://localhost:9000/v1");
    assert_eq!(shown["endpoints"][0]["forward"], Value::Null);
    let (_, id) = run(&mut app, on("chat", true));
    app.settle();
    let ready = now(&mut app, &id);
    assert_eq!(ready["state"], "succeeded", "{ready}");
    let endpoint = &ready["endpoints"][0];
    assert_eq!(endpoint["url"], "http://localhost:9000/v1");
    assert_eq!(endpoint["forward"]["state"]["state"], "up", "{endpoint}");
    assert_eq!(app.read(|state, _| state.tunnels().count()), 1);

    assert!(ask(&mut app, close_forward(9000, true)).ok);
    app.settle();
    let closed = now(&mut app, &id);
    assert_eq!(closed["endpoints"][0]["forward"], Value::Null);
}

#[gpui::test]
fn a_runtimes_name_is_not_taken_twice(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(CHANGES_ALLOWED, MockScenario::single()));
    let named = |yes| RunPluginArgs {
        name: Some("chat".into()),
        ..llama(yes)
    };
    let (_, id) = run(&mut app, named(true));
    app.settle();
    assert_eq!(
        now(&mut app, &id)["endpoints"][0]["forward"]["state"]["state"],
        "up"
    );
    for yes in [false, true] {
        assert_eq!(refused(&mut app, named(yes)), Code::InvalidRequest);
        let again = ask(&mut app, start(None, Some("chat"), yes));
        assert_eq!(refusal(again), Code::InvalidRequest);
    }

    // Free again once its runtime stopped. What the plugin served is not on the new one.
    assert!(ask(&mut app, stop("chat", None, true)).ok);
    app.settle();
    assert!(ask(&mut app, start(None, Some("chat"), true)).ok);
    app.settle();
    assert!(ask(&mut app, forward("chat", Some(8000), None, true)).ok);
    app.settle();
    assert_eq!(app.read(|state, _| state.tunnels().count()), 1);
    let ended = now(&mut app, &id);
    assert_eq!(ended["state"], "succeeded");
    assert_eq!(ended["endpoints"][0]["forward"], Value::Null, "{ended}");
}

#[gpui::test]
fn a_plugin_that_fails_stops_the_runtime_started_for_it(cx: &mut TestAppContext) {
    let failing = MockFailures {
        plugin_fail_stage: Some("download".into()),
        ..MockFailures::default()
    };
    let mut app = TestApp::with(
        cx,
        Options {
            failures: failing.clone(),
            ..options(CHANGES_ALLOWED, MockScenario::single())
        },
    );
    let (_, id) = run(&mut app, llama(true));
    app.settle();
    let failed = now(&mut app, &id);
    assert_eq!(failed["state"], "failed", "{failed}");
    assert_eq!(failed["error"]["kind"], "plugin_run_failed");
    assert_eq!(failed["error"]["params"]["stage"], "download");
    assert_eq!(failed["status"]["state"], "failed");
    assert_eq!(failed["endpoints"][0]["forward"], Value::Null);
    assert!(
        failed["log"]
            .as_str()
            .is_some_and(|log| log.contains("[mock] download: working"))
    );
    assert!(runtimes_left(&app).is_empty(), "nothing is left billing");

    // On a runtime that was there before, only the plugin ends.
    app.set_failures(MockFailures::default());
    run(
        &mut app,
        RunPluginArgs {
            name: Some("kept".into()),
            ..llama(true)
        },
    );
    app.settle();
    app.set_failures(failing);
    let shown = preview(&mut app, on("kept", false));
    assert_eq!(shown["runtime"]["label"], "kept");
    assert_eq!(shown["new_runtime"], Value::Null);
    assert_eq!(shown["stops_runtime_on_failure"], false);
    let (_, id) = run(&mut app, on("kept", true));
    app.settle();
    assert_eq!(now(&mut app, &id)["state"], "failed");
    assert_eq!(runtimes_left(&app), [Some("kept".to_owned())]);
}

#[gpui::test]
fn cancelling_a_plugin_stops_the_runtime_started_for_it(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(CHANGES_ALLOWED, MockScenario::single()));
    let (_, id) = run(&mut app, llama(true));
    let shown = data(ask(&mut app, cancel(&id, false)));
    assert_eq!(shown["preview"]["operation"]["id"], id.as_str());
    assert!(
        !app.read(|state, _| state.is_cancelling_run()),
        "a preview cancels nothing"
    );
    let (cancelling, _) = followed(ask(&mut app, cancel(&id, true)));
    assert_eq!(cancelling["state"], "running");
    assert_eq!(cancelling["cancelling"], true);
    let plugin = app_name(&mut app);
    let notice = app.cx.update(|_, cx| {
        i18n::tr_args(
            cx,
            keys::CTL_CANCELLING_PLUGIN_TOAST,
            &[("plugin", &plugin)],
        )
    });
    assert!(app.toasts().contains(&notice), "{:?}", app.toasts());

    app.settle();
    let ended = now(&mut app, &id);
    assert_eq!(ended["state"], "cancelled", "{ended}");
    assert_eq!(ended["error"], Value::Null);
    assert_eq!(ended["cancelling"], false);
    assert_eq!(
        app.read(|state, _| state.plugin_run().map(|run| run.phase.clone())),
        Some(RunPhase::Cancelled)
    );
    assert!(runtimes_left(&app).is_empty(), "nothing is left billing");
    assert_eq!(
        refusal(ask(&mut app, cancel(&id, true))),
        Code::OperationEnded
    );
}

#[gpui::test]
fn a_plugin_that_cannot_run_is_refused(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(CHANGES_ALLOWED, MockScenario::demo()));
    let unknown = RunPluginArgs {
        plugin: "no-such-plugin".into(),
        ..RunPluginArgs::default()
    };
    assert_eq!(refused(&mut app, unknown), Code::NoSuchPlugin);
    let without = RunPluginArgs {
        inputs: Default::default(),
        ..on("a100-7f3a", true)
    };
    assert_eq!(
        refused(&mut app, without),
        Code::InvalidInput,
        "it needs a model"
    );
    for (id, value) in [
        ("colour", "red"),
        ("port", "eighty"),
        ("quant", "Q0"),
        ("api_key", API_KEY),
        // Colab's own port.
        ("port", "8080"),
    ] {
        let response = ask(
            &mut app,
            Command::RunPlugin(with_input(on("a100-7f3a", true), id, value)),
        );
        let message = response
            .error
            .as_ref()
            .and_then(|failure| failure.message.clone())
            .unwrap_or_default();
        assert!(!message.contains(API_KEY), "{message}");
        assert_eq!(refusal(response), Code::InvalidInput, "{id}={value}");
    }
    let both = RunPluginArgs {
        accelerator: Some(Accelerator::T4),
        ..on("a100-7f3a", true)
    };
    assert_eq!(refused(&mut app, both), Code::InvalidRequest);
    assert_eq!(
        refused(&mut app, llama(true)),
        Code::SessionLimitReached,
        "the account has as many runtimes as the app starts"
    );
    assert_eq!(refused(&mut app, on("nothing", true)), Code::NoSuchRuntime);
    assert_eq!(
        refused(&mut app, on("cpu-0b5e", true)),
        Code::AccountNotActive
    );
    let in_the_browser = data(ask(&mut app, Command::Sessions))["runtimes"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|runtime| runtime["managed"] == false)
        .and_then(|runtime| runtime["id"]["endpoint"].as_str().map(str::to_owned))
        .expect("the runtime opened in the browser");
    assert_eq!(
        refused(&mut app, on(&in_the_browser, true)),
        Code::NotManaged
    );

    // Its port here is taken by a forward to another runtime.
    assert!(ask(&mut app, forward("t4-91c2", Some(8000), None, true)).ok);
    app.settle();
    assert_eq!(refused(&mut app, on("a100-7f3a", true)), Code::PortInUse);
    let elsewhere = with_input(on("a100-7f3a", false), "port", "8001");
    assert_eq!(
        preview(&mut app, elsewhere)["endpoints"][0]["remote_port"],
        8001
    );

    app.update(|state, cx| state.set_plugin_enabled(PLUGIN.into(), false, cx));
    assert_eq!(
        refused(&mut app, on("a100-7f3a", true)),
        Code::PluginDisabled
    );
    assert!(
        app.read(|state, _| state.plugin_run().is_none()),
        "nothing ran"
    );
    assert_eq!(app.route(), Route::Overview);
}

#[gpui::test]
fn running_a_plugin_needs_changes_allowed(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, options(ALLOWED, MockScenario::single()));
    for yes in [false, true] {
        assert_eq!(refused(&mut app, llama(yes)), Code::ChangesOff);
    }
    app.settle();
    assert!(runtimes_left(&app).is_empty());
}
