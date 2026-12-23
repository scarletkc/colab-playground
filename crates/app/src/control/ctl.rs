//! `colab-playground ctl`: asks the copy that owns the state and prints its answer. It never
//! builds a backend, starts a process or opens a window, so it cannot become an owner.

use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fmt, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use colab_playground_core::{
    backend::BackendKind as Flavor,
    cli::RESERVED_VM_PORT,
    sessions::{Accelerator, validate_session_name},
    tunnel::validate_health_path,
};

use super::{
    CancelArgs, CloseForwardArgs, Code, Command, Endpoint, ExecArgs, ForwardArgs, MAX_CODE_BYTES,
    OperationArgs, OperationState, PROTOCOL_VERSION, RefreshArgs, Request, Response, RunPluginArgs,
    Secret, StartArgs, SwitchAccountArgs, TransferArgs, endpoint_file, kind_name,
    owner::ANSWER_TIMEOUT, state_dir,
};
use crate::backend::{BackendError, Build, resolve_flavor};
use colab_playground_core::backend::CodeLanguage;

/// Windows retries a refused loopback connection for about two seconds before it reports the
/// refusal; a live owner's port completes the connection at once.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The owner answers within its own wait for the foreground; this leaves room for the trip.
const REPLY_TIMEOUT: Duration = Duration::from_secs(ANSWER_TIMEOUT.as_secs() + 5);
/// Far above any answer (a few hundred runtimes), so only a peer that is not an owner hits it.
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
/// How often `operation --wait` asks again. Waiting is a series of short requests rather than
/// one held open: the owner answers one connection at a time, and a client killed while it
/// waits then leaves nothing behind.
const WAIT_POLL: Duration = Duration::from_secs(1);
/// The most `run-plugin` reads for its secrets, far above what tokens and passwords take.
const MAX_SECRETS_BYTES: usize = 64 * 1024;

/// The commands `ctl` offers, in the order its usage lists them.
const COMMANDS: [&str; 19] = [
    "status",
    "accounts",
    "sessions",
    "usage",
    "plugins",
    "start",
    "stop",
    "extend",
    "forward",
    "close-forward",
    "set-auto-stop",
    "refresh",
    "switch-account",
    "operation",
    "cancel",
    "exec",
    "run-plugin",
    "upload",
    "download",
];
const RUNTIME: &str = "a runtime: its session name, its name in the Colab CLI or its endpoint, as `sessions` lists them";
const ACCOUNT: &str = "an account: its email or id, as `accounts` lists them";
const LOCAL_PORT: &str = "the port on this computer that the forward listens on";
const OPERATION_ID: &str = "the operation's id, as the command that began it answered";
const CODE: &str = "code to run: --code <code>, or --file <path> (- for standard input)";
const PLUGIN: &str = "a plugin: its id, as `plugins` lists them";
const FILE: &str = "a file to copy: --file <path>";

// The values an argument takes, in words. A check says them when it refuses a value, and an MCP
// tool says them where it describes the argument, so what a tool says it takes is what is checked.

/// What a session name is made of, as core's `validate_session_name` checks it.
pub(super) const NAME_RULE: &str =
    "1 to 63 letters, digits, '.', '_' or '-', starting with a letter or digit";
pub(super) const PORT_RULE: &str = "a port number from 1 to 65535";
pub(super) const HEALTH_RULE: &str =
    "a path that starts with '/' and has no spaces, such as /health";

pub(super) const PATH_RULE: &str = "a path";

pub(super) fn hardware_rule() -> String {
    format!("one of {}", hardware_choices(", "))
}

pub(super) fn runtime_port_rule() -> String {
    format!("{PORT_RULE} other than {RESERVED_VM_PORT}, which Colab keeps")
}

/// What a command takes besides the backend flags, in the order its usage shows it. The MCP
/// tool of each command takes the same arguments under the same names, with `_` for `-`, but
/// for the flags of `exec` that a tool call has no use for (a file, a flag for a language) and
/// those of `run-plugin` (one object holds its inputs, and a tool call carries no secret); a
/// test in `mcp.rs` holds the two together.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Takes {
    /// The word after the command, for one that acts on something: its name in the usage
    /// (`<runtime>`), and what it is, for the error that it is missing.
    pub target: Option<(&'static str, &'static str)>,
    pub flags: &'static [&'static str],
}

pub(super) fn takes(command: &str) -> Takes {
    let runtime = Some(("runtime", RUNTIME));
    let id = Some(("id", OPERATION_ID));
    let (target, flags): (_, &'static [&'static str]) = match command {
        "start" => (None, &["--hardware", "--name", "--yes"]),
        "stop" | "extend" | "set-auto-stop" => (runtime, &["--account", "--yes"]),
        "forward" => (
            runtime,
            &["--port", "--local-port", "--health", "--account", "--yes"],
        ),
        "close-forward" => (Some(("local-port", LOCAL_PORT)), &["--yes"]),
        "refresh" => (None, &["--yes"]),
        "switch-account" => (Some(("account", ACCOUNT)), &["--yes"]),
        "operation" => (id, &["--wait"]),
        "cancel" => (id, &["--yes"]),
        "exec" => (
            runtime,
            &["--code", "--file", "--bash", "--account", "--yes"],
        ),
        "run-plugin" => (
            Some(("plugin", PLUGIN)),
            &[
                "--input",
                "--secret",
                "--runtime",
                "--account",
                "--hardware",
                "--name",
                "--yes",
            ],
        ),
        "upload" | "download" => (
            runtime,
            &["--file", "--to", "--overwrite", "--account", "--yes"],
        ),
        // The commands that read take nothing.
        _ => (None, &[]),
    };
    Takes { target, flags }
}

/// A checked `ctl` command line.
#[derive(Clone, Debug, PartialEq)]
pub struct CtlArgs {
    pub command: Command,
    pub flavor: Flavor,
    /// `operation --wait`: how long to wait for the operation to end.
    pub wait: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CtlError {
    UnknownArgument(String),
    MissingCommand,
    TwoCommands(&'static str, &'static str),
    /// A flag without its value.
    MissingValue(&'static str),
    InvalidValue {
        flag: &'static str,
        value: String,
        expected: String,
    },
    /// A flag the command does not take.
    NotForCommand {
        flag: &'static str,
        command: &'static str,
    },
    /// A command that acts on something, without it.
    MissingTarget {
        command: &'static str,
        what: &'static str,
    },
    /// Both `--mock` and `--real`, or a bad `COLAB_PLAYGROUND_BACKEND`.
    Backend(BackendError),
    /// Two flags that each give the same thing.
    BothGiven(&'static str, &'static str),
    /// Code for `exec` that cannot be sent: where it came from, and why.
    UnusableCode {
        source: String,
        reason: String,
    },
    /// A path on this computer that cannot be used, and why.
    UnusablePath {
        path: String,
        reason: String,
    },
    /// An argument that is not valid Unicode, as the operating system gave it.
    NotText(String),
    /// A flag that only means something with another one.
    Needs {
        flag: &'static str,
        needs: &'static str,
    },
    /// A flag that names the same input more than once.
    GivenTwice {
        flag: &'static str,
        id: String,
    },
    /// Secrets on standard input that cannot be sent: why, without what was read.
    UnusableSecrets(String),
}

impl fmt::Display for CtlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CtlError::UnknownArgument(arg) => write!(f, "unknown argument {arg:?}"),
            CtlError::MissingCommand => write!(f, "name a command: {}", COMMANDS.join(", ")),
            CtlError::TwoCommands(first, second) => {
                write!(f, "give one command, not both {first} and {second}")
            }
            CtlError::MissingValue(flag) => write!(f, "{flag} needs a value"),
            CtlError::InvalidValue {
                flag,
                value,
                expected,
            } => write!(f, "{flag} {value:?} is not {expected}"),
            CtlError::NotForCommand { flag, command } => {
                write!(f, "{command} does not take {flag}")
            }
            CtlError::MissingTarget { command, what } => write!(f, "{command} needs {what}"),
            CtlError::Backend(error) => error.fmt(f),
            CtlError::BothGiven(first, second) => write!(f, "give {first} or {second}, not both"),
            CtlError::UnusableCode { source, reason } => write!(f, "{source}: {reason}"),
            CtlError::UnusablePath { path, reason } => write!(f, "{path:?}: {reason}"),
            CtlError::NotText(arg) => write!(
                f,
                "argument {arg:?} is not valid Unicode; code for exec at a path that is not can \
                 come on standard input, with --file -"
            ),
            CtlError::Needs { flag, needs } => write!(f, "{flag} goes with {needs}"),
            CtlError::GivenTwice { flag, id } => write!(f, "{flag} gives {id:?} more than once"),
            CtlError::UnusableSecrets(reason) => {
                write!(f, "standard input, one line for each --secret: {reason}")
            }
        }
    }
}

impl std::error::Error for CtlError {}

/// The hardware `--hardware` takes, as the CLI names it (`CPU` for none).
pub(super) fn hardware_labels() -> impl Iterator<Item = &'static str> {
    Accelerator::ALL
        .into_iter()
        .map(|accelerator| match accelerator {
            Accelerator::None => "CPU",
            other => other.as_str(),
        })
}

/// The commands `ctl` offers, for the test that gives each of them an MCP tool.
#[cfg(test)]
pub(super) fn commands() -> &'static [&'static str] {
    &COMMANDS
}

fn hardware_choices(separator: &str) -> String {
    hardware_labels().collect::<Vec<_>>().join(separator)
}

/// How to call `ctl`, printed with any argument error and for `--help`.
pub fn usage() -> String {
    // A build without demo data has no copy on it to ask.
    let backends = if Build::CURRENT.mock {
        "[--real | --mock]"
    } else {
        "[--real]"
    };
    let hardware = hardware_choices("|");
    format!(
        "usage: colab-playground ctl <command> {backends}
  status | accounts | sessions | usage | plugins
  start [--hardware <{hardware}>] [--name <name>] [--yes]
  stop <runtime> [--account <account>] [--yes]
  extend <runtime> [--account <account>] [--yes]
  forward <runtime> [--port <port>] [--local-port <port>] [--health <path>]
          [--account <account>] [--yes]
  close-forward <local-port> [--yes]
  set-auto-stop <runtime> [--account <account>] [--yes]
  refresh [--yes]
  switch-account <account> [--yes]
  operation <id> [--wait <seconds>]
  cancel <id> [--yes]
  exec <runtime> (--code <code> | --file <path|->) [--bash]
       [--account <account>] [--yes]
  run-plugin <plugin> [--input <id>=<value>]... [--secret <id>]...
             [--runtime <runtime> [--account <account>] |
              [--hardware <{hardware}>] [--name <name>]] [--yes]
  upload <runtime> --file <path> [--to <path>] [--overwrite]
         [--account <account>] [--yes]
  download <runtime> --file <path> [--to <path>] [--overwrite]
           [--account <account>] [--yes]
Prints the running Colab Playground's answer as one line of JSON. It must allow control from
the command line (Settings); the commands that take --yes need it to allow changes too, and
without --yes they change nothing and answer with what they would do. <runtime> is a session
name, a name in the Colab CLI or an endpoint as `sessions` lists them (after --, for a name that
starts with -), <account> an email or id as `accounts` lists them.
A change answers with an operation <id>; a wait that runs out leaves the operation running.
exec runs Python, or Bash with --bash.
run-plugin runs <plugin>, an id as `plugins` lists them, on a new runtime or on --runtime. A
secret input is never an argument: --secret names it, and its value is a line of standard input.
upload copies a file of this computer to /content on <runtime>, download one of <runtime> to
this folder; --to names another folder or the file to write, and --overwrite replaces a file
that is there. A path on <runtime> starts at /content unless it starts with /."
    )
}

/// A port number, or the error that names `flag` and `expected`.
fn port(flag: &'static str, value: &str, expected: &str) -> Result<u16, CtlError> {
    value
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| CtlError::InvalidValue {
            flag,
            value: value.to_owned(),
            expected: expected.to_owned(),
        })
}

// The checks of one value, shared with the arguments of the MCP tools (`flag` names the value in
// the error), so both refuse what the other refuses.

pub(super) fn check_hardware(flag: &'static str, value: &str) -> Result<Accelerator, CtlError> {
    Accelerator::from_label(value).ok_or_else(|| CtlError::InvalidValue {
        flag,
        value: value.to_owned(),
        expected: hardware_rule(),
    })
}

pub(super) fn check_name(flag: &'static str, value: &str) -> Result<(), CtlError> {
    validate_session_name(value).map_err(|_| CtlError::InvalidValue {
        flag,
        value: value.to_owned(),
        expected: format!("a session name: {NAME_RULE}"),
    })
}

pub(super) fn check_seconds(flag: &'static str, value: &str) -> Result<Duration, CtlError> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .ok_or_else(|| CtlError::InvalidValue {
            flag,
            value: value.to_owned(),
            expected: "a number of seconds".to_owned(),
        })
}

/// A port on the runtime, where 8080 is Colab's own.
pub(super) fn check_runtime_port(flag: &'static str, value: &str) -> Result<u16, CtlError> {
    let expected = runtime_port_rule();
    match port(flag, value, &expected)? {
        RESERVED_VM_PORT => Err(CtlError::InvalidValue {
            flag,
            value: value.to_owned(),
            expected,
        }),
        port => Ok(port),
    }
}

/// A port on this computer.
pub(super) fn check_port(flag: &'static str, value: &str) -> Result<u16, CtlError> {
    port(flag, value, PORT_RULE)
}

pub(super) fn check_health(flag: &'static str, value: &str) -> Result<(), CtlError> {
    validate_health_path(value).map_err(|_| CtlError::InvalidValue {
        flag,
        value: value.to_owned(),
        expected: HEALTH_RULE.to_owned(),
    })
}

/// A path to a file, on this computer or on the runtime.
pub(super) fn check_path(flag: &'static str, value: &str) -> Result<(), CtlError> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(CtlError::InvalidValue {
            flag,
            value: value.to_owned(),
            expected: PATH_RULE.to_owned(),
        });
    }
    Ok(())
}

/// Whether a plugin goes on a runtime that is there or on a new one, never half of each. `names`
/// is what the caller calls the runtime, the new one's hardware and name, and the account.
pub(crate) fn check_run_target(
    args: &RunPluginArgs,
    names: [&'static str; 4],
) -> Result<(), CtlError> {
    let [runtime, hardware, name, account] = names;
    if args.runtime.is_none() {
        // A new runtime is on the active account, whatever else is asked.
        return match args.account {
            Some(_) => Err(CtlError::Needs {
                flag: account,
                needs: runtime,
            }),
            None => Ok(()),
        };
    }
    if args.accelerator.is_some() {
        return Err(CtlError::BothGiven(runtime, hardware));
    }
    if args.name.is_some() {
        return Err(CtlError::BothGiven(runtime, name));
    }
    Ok(())
}

/// The code that [`check_code`] takes, in words.
pub(super) fn code_rule() -> String {
    format!("at most {MAX_CODE_BYTES} bytes of text, not all blank")
}

/// Code to run, as read from `source`: at most [`MAX_CODE_BYTES`] of UTF-8 text, not all blank.
pub(super) fn check_code(source: &str, bytes: Vec<u8>) -> Result<String, CtlError> {
    let unusable = |reason: String| CtlError::UnusableCode {
        source: source.to_owned(),
        reason,
    };
    if bytes.len() > MAX_CODE_BYTES {
        return Err(unusable(format!(
            "more than the {MAX_CODE_BYTES} bytes of code that one run takes"
        )));
    }
    let code = String::from_utf8(bytes).map_err(|_| unusable("not UTF-8 text".to_owned()))?;
    if code.trim().is_empty() {
        return Err(unusable("no code to run".to_owned()));
    }
    Ok(code)
}

/// The value of `flag`: after `=`, or the next argument unless that is a flag too.
pub(super) fn value_of<'a>(
    flag: &'static str,
    inline: Option<&'a str>,
    rest: &mut impl Iterator<Item = &'a str>,
) -> Result<&'a str, CtlError> {
    match inline {
        Some(value) => Ok(value),
        None => rest
            .next()
            .filter(|value| !value.starts_with("--"))
            .ok_or(CtlError::MissingValue(flag)),
    }
}

/// Checks every argument first: `Ok(None)` asks for the usage, which needs no backend, so
/// `--help` answers in every build. The backend is chosen as the app chooses it for `build`
/// (flag, then `env`, then the build default), from the arguments read as flags only (a value
/// such as `--name --real` is refused, never taken for the flag), so a `ctl` of a debug build
/// without `--real` can never reach an owner on the real backend.
pub fn parse_args<S: AsRef<str>>(
    args: &[S],
    env: Option<&str>,
    build: Build,
) -> Result<Option<CtlArgs>, CtlError> {
    let mut words: Vec<&str> = Vec::new();
    let mut backends: Vec<&str> = Vec::new();
    let mut given: Vec<&'static str> = Vec::new();
    let (mut help, mut yes) = (false, false);
    let (mut hardware, mut name, mut account, mut wait) = (None, None, None, None);
    let (mut remote_port, mut local_port, mut health) = (None, None, None);
    let (mut code, mut file, mut bash) = (None, None, false);
    let (mut to, mut overwrite) = (None, false);
    let (mut runtime, mut inputs, mut secrets) = (None, Vec::new(), Vec::new());
    let mut rest = args.iter().map(AsRef::as_ref);
    while let Some(arg) = rest.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        // Stores a flag's value and counts the flag as given, for the check against the command.
        let mut value = |flag: &'static str, slot: &mut Option<_>| {
            *slot = Some(value_of(flag, inline, &mut rest)?);
            given.push(flag);
            Ok::<_, CtlError>(())
        };
        match (flag, inline) {
            ("--mock", None) => backends.push("--mock"),
            ("--real", None) => backends.push("--real"),
            ("--help" | "-h", None) => help = true,
            ("--yes", None) => {
                yes = true;
                given.push("--yes");
            }
            ("--hardware", _) => value("--hardware", &mut hardware)?,
            ("--name", _) => value("--name", &mut name)?,
            ("--account", _) => value("--account", &mut account)?,
            ("--wait", _) => value("--wait", &mut wait)?,
            ("--port", _) => value("--port", &mut remote_port)?,
            ("--local-port", _) => value("--local-port", &mut local_port)?,
            ("--health", _) => value("--health", &mut health)?,
            ("--code", _) => value("--code", &mut code)?,
            ("--file", _) => value("--file", &mut file)?,
            ("--to", _) => value("--to", &mut to)?,
            ("--overwrite", None) => {
                overwrite = true;
                given.push("--overwrite");
            }
            ("--runtime", _) => value("--runtime", &mut runtime)?,
            ("--input", _) => {
                let mut input = None;
                value("--input", &mut input)?;
                inputs.extend(input);
            }
            ("--secret", _) => {
                let mut secret = None;
                value("--secret", &mut secret)?;
                secrets.extend(secret);
            }
            ("--bash", None) => {
                bash = true;
                given.push("--bash");
            }
            ("--", None) => {
                // A name from the Colab CLI can start with `-`: after `--`, nothing is a flag.
                words.extend(rest.by_ref());
                break;
            }
            _ if arg.starts_with('-') => return Err(CtlError::UnknownArgument(arg.to_owned())),
            _ => words.push(arg),
        }
    }
    let command = match words.first() {
        None => None,
        Some(word) => Some(
            *COMMANDS
                .iter()
                .find(|known| *known == word)
                .ok_or_else(|| CtlError::UnknownArgument((*word).to_owned()))?,
        ),
    };
    let Takes { target, flags } = command.map(takes).unwrap_or_default();
    if let Some(command) = command {
        if let Some(flag) = given.iter().find(|flag| !flags.contains(flag)) {
            return Err(CtlError::NotForCommand { flag, command });
        }
        let extra = words.get(if target.is_some() { 2 } else { 1 });
        if let Some(extra) = extra {
            return Err(match COMMANDS.iter().find(|known| *known == extra) {
                Some(second) => CtlError::TwoCommands(command, second),
                None => CtlError::UnknownArgument((*extra).to_owned()),
            });
        }
    }
    let accelerator = hardware
        .map(|value| check_hardware("--hardware", value))
        .transpose()?;
    if let Some(value) = name {
        check_name("--name", value)?;
    }
    let wait = wait
        .map(|value| check_seconds("--wait", value))
        .transpose()?;
    let remote_port = remote_port
        .map(|value| check_runtime_port("--port", value))
        .transpose()?;
    let local_port = local_port
        .map(|value| check_port("--local-port", value))
        .transpose()?;
    if let Some(path) = health {
        check_health("--health", path)?;
    }
    let inputs = check_inputs(&inputs)?;
    if let Some(id) = twice(&secrets) {
        return Err(CtlError::GivenTwice {
            flag: "--secret",
            id: id.to_owned(),
        });
    }
    if help {
        return Ok(None);
    }
    let command = command.ok_or(CtlError::MissingCommand)?;
    let target = match target {
        Some((_, what)) => Some(
            words
                .get(1)
                .map(|word| (*word).to_owned())
                .ok_or(CtlError::MissingTarget { command, what })?,
        ),
        None => None,
    };
    // Before `exec` reads its code, or `run-plugin` its secrets: a command line refused for its
    // backend never waits on standard input.
    let flavor = resolve_flavor(&backends, env, build).map_err(CtlError::Backend)?;
    let runtime_args = |runtime| super::RuntimeArgs {
        runtime,
        account: account.map(str::to_owned),
        yes,
    };
    let transfer_args = |runtime| {
        let file = file.ok_or(CtlError::MissingTarget {
            command,
            what: FILE,
        })?;
        check_path("--file", file)?;
        if let Some(to) = to {
            check_path("--to", to)?;
        }
        Ok(TransferArgs {
            runtime,
            account: account.map(str::to_owned),
            file: file.to_owned(),
            to: to.map(str::to_owned),
            overwrite,
            yes,
        })
    };
    let command = match (command, target) {
        ("start", _) => Command::Start(StartArgs {
            accelerator,
            name: name.map(str::to_owned),
            yes,
        }),
        ("stop", Some(runtime)) => Command::Stop(runtime_args(runtime)),
        ("extend", Some(runtime)) => Command::Extend(runtime_args(runtime)),
        ("forward", Some(runtime)) => Command::Forward(ForwardArgs {
            runtime,
            account: account.map(str::to_owned),
            remote_port,
            local_port,
            health_path: health.map(str::to_owned),
            yes,
        }),
        ("close-forward", Some(local)) => Command::CloseForward(CloseForwardArgs {
            local_port: port("close-forward", &local, PORT_RULE)?,
            yes,
        }),
        ("set-auto-stop", Some(runtime)) => Command::SetAutoStop(runtime_args(runtime)),
        ("refresh", _) => Command::Refresh(RefreshArgs { yes }),
        ("switch-account", Some(wanted)) => Command::SwitchAccount(SwitchAccountArgs {
            account: wanted,
            yes,
        }),
        ("operation", Some(id)) => Command::Operation(OperationArgs { id }),
        ("cancel", Some(id)) => Command::Cancel(CancelArgs { id, yes }),
        ("exec", Some(runtime)) => Command::Exec(ExecArgs {
            runtime,
            account: account.map(str::to_owned),
            language: if bash {
                CodeLanguage::Bash
            } else {
                CodeLanguage::Python
            },
            code: load_code(code, file)?,
            yes,
        }),
        ("run-plugin", Some(plugin)) => {
            let mut args = RunPluginArgs {
                plugin,
                inputs,
                secrets: BTreeMap::new(),
                runtime: runtime.map(str::to_owned),
                account: account.map(str::to_owned),
                accelerator,
                name: name.map(str::to_owned),
                yes,
            };
            check_run_target(&args, ["--runtime", "--hardware", "--name", "--account"])?;
            if !secrets.is_empty() {
                args.secrets = read_secrets(&secrets, io::stdin().lock())?;
            }
            Command::RunPlugin(args)
        }
        ("upload", Some(runtime)) => Command::Upload(transfer_args(runtime)?),
        ("download", Some(runtime)) => Command::Download(transfer_args(runtime)?),
        (read, _) => Command::READ
            .into_iter()
            .find(|known| known.name() == read)
            .expect("every other command reads and takes no arguments"),
    };
    Ok(Some(CtlArgs {
        command,
        flavor,
        wait,
    }))
}

/// The first of `ids` that is there more than once.
fn twice<'a>(ids: &[&'a str]) -> Option<&'a str> {
    ids.iter()
        .enumerate()
        .find(|(at, id)| ids[..*at].contains(id))
        .map(|(_, id)| *id)
}

/// The inputs of `--input <id>=<value>`, each given once: the last of two would hide the other.
fn check_inputs(given: &[&str]) -> Result<BTreeMap<String, String>, CtlError> {
    let mut inputs = BTreeMap::new();
    for pair in given {
        let (id, value) = pair
            .split_once('=')
            .filter(|(id, _)| !id.is_empty())
            .ok_or_else(|| CtlError::InvalidValue {
                flag: "--input",
                value: (*pair).to_owned(),
                expected: "an input's id and its value, such as port=8001".to_owned(),
            })?;
        if inputs.insert(id.to_owned(), value.to_owned()).is_some() {
            return Err(CtlError::GivenTwice {
                flag: "--input",
                id: id.to_owned(),
            });
        }
    }
    Ok(inputs)
}

/// The values of the secret inputs `ids`, one line of `reader` for each, in their order. A
/// command line shows in the shell's history and to other programs on this computer.
fn read_secrets(ids: &[&str], reader: impl Read) -> Result<BTreeMap<String, Secret>, CtlError> {
    let unusable = |reason: String| CtlError::UnusableSecrets(reason);
    let mut bytes = Vec::new();
    reader
        .take(MAX_SECRETS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| unusable(error.to_string()))?;
    if bytes.len() > MAX_SECRETS_BYTES {
        return Err(unusable(format!("more than {MAX_SECRETS_BYTES} bytes")));
    }
    let text = String::from_utf8(bytes).map_err(|_| unusable("not UTF-8 text".to_owned()))?;
    // Without the spaces around it, as the window's form takes a value.
    let lines: Vec<&str> = text.trim_end().lines().map(str::trim).collect();
    if lines.len() != ids.len() {
        return Err(unusable(format!(
            "{} given for {}",
            lines.len(),
            ids.join(", ")
        )));
    }
    ids.iter()
        .zip(lines)
        .map(|(id, line)| match line {
            "" => Err(unusable(format!("the one for {id} is blank"))),
            line => Ok(((*id).to_owned(), Secret::new(line))),
        })
        .collect()
}

/// The code `exec` runs: the text of `--code`, or what the file `--file` names holds (`-`:
/// standard input). Read only once every argument is checked, and never more than one byte past
/// what `exec` takes.
fn load_code(code: Option<&str>, file: Option<&str>) -> Result<String, CtlError> {
    let (source, read) = match (code, file) {
        (Some(_), Some(_)) => return Err(CtlError::BothGiven("--code", "--file")),
        (None, None) => {
            return Err(CtlError::MissingTarget {
                command: "exec",
                what: CODE,
            });
        }
        (Some(code), None) => ("--code".to_owned(), Ok(code.as_bytes().to_vec())),
        (None, Some("-")) => ("--file -".to_owned(), read_code(io::stdin().lock())),
        (None, Some(path)) => (
            format!("--file {path}"),
            fs::File::open(path).and_then(read_code),
        ),
    };
    let bytes = read.map_err(|error| CtlError::UnusableCode {
        source: source.clone(),
        reason: error.to_string(),
    })?;
    check_code(&source, bytes)
}

fn read_code(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_CODE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `path` from the folder `ctl` runs in; that folder when it is empty.
fn from_here(path: &str) -> Result<String, CtlError> {
    let unusable = |reason: String| CtlError::UnusablePath {
        path: path.to_owned(),
        reason,
    };
    env::current_dir()
        .and_then(|here| std::path::absolute(here.join(path)))
        .map_err(|error| unusable(error.to_string()))?
        .into_os_string()
        .into_string()
        .map_err(|_| unusable("the folder it is in has a name that is not valid Unicode".into()))
}

/// What `ctl` prints, and its exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// One line of JSON, or the usage for `--help`.
    pub stdout: String,
    pub stderr: Option<String>,
    pub code: i32,
}

/// Exit code of a request the owner (or the lack of one) refused.
pub(super) const FAILED: i32 = 1;
/// Exit code of a command line that was not checked out, as for the app itself.
pub(super) const MISUSED: i32 = 2;

/// Runs `ctl` with `args` (after `ctl`), as the operating system gave them. `backend_env` and
/// `config_override` are the values of `COLAB_PLAYGROUND_BACKEND` and
/// `COLAB_PLAYGROUND_CONFIG_DIR`.
pub fn run<S: AsRef<OsStr>>(
    args: &[S],
    backend_env: Option<&str>,
    config_override: Option<OsString>,
) -> Outcome {
    let parsed = text(args)
        .and_then(|args| parse_args(&args, backend_env, Build::CURRENT))
        .and_then(|mut parsed| {
            if let Some(parsed) = &mut parsed {
                parsed.command.place_local(from_here)?;
            }
            Ok(parsed)
        });
    let parsed = match parsed {
        Ok(Some(parsed)) => parsed,
        Ok(None) => {
            return Outcome {
                stdout: usage(),
                stderr: None,
                code: 0,
            };
        }
        Err(error) => {
            let response = Response::failure(None, Code::InvalidArguments, Some(error.to_string()));
            return Outcome {
                stdout: serde_json::to_value(response)
                    .unwrap_or_default()
                    .to_string(),
                stderr: Some(format!("colab-playground ctl: {error}\n{}", usage())),
                code: MISUSED,
            };
        }
    };
    let dir = state_dir(parsed.flavor, config_override);
    let answer = ask(dir.as_deref(), parsed.flavor, &parsed.command, parsed.wait);
    let ok = answer.get("ok") == Some(&serde_json::Value::Bool(true));
    Outcome {
        stdout: answer.to_string(),
        stderr: None,
        code: if ok { 0 } else { FAILED },
    }
}

/// Asks the owner of `dir`'s state on `flavor` (`None`: no folder holds it) and, given `wait`,
/// follows the operation in the answer for that long. Returns what `ctl` prints: a JSON object
/// with `ok` and `backend`, a refusal included.
pub(super) fn ask(
    dir: Option<&Path>,
    flavor: Flavor,
    command: &Command,
    wait: Option<Duration>,
) -> serde_json::Value {
    let answer = match dir {
        Some(dir) => {
            let ask = || request(dir, flavor, command.clone());
            match wait {
                Some(wait) => wait_for(ask, wait, WAIT_POLL, thread::sleep),
                None => ask(),
            }
        }
        None => Err(Response::failure(
            Some(flavor),
            Code::NotRunning,
            Some("no folder for this backend's state was found".to_owned()),
        )),
    };
    answer.unwrap_or_else(|failure| serde_json::to_value(failure).unwrap_or_default())
}

/// `args` as text, which every argument `ctl` takes is.
fn text<S: AsRef<OsStr>>(args: &[S]) -> Result<Vec<&str>, CtlError> {
    args.iter()
        .map(|arg| {
            let arg = arg.as_ref();
            arg.to_str()
                .ok_or_else(|| CtlError::NotText(arg.to_string_lossy().into_owned()))
        })
        .collect()
}

/// Asks with `ask` until the operation in the answer has ended, the answer is not one about a
/// running operation (a refusal, an unknown id), or `wait` has passed, sleeping `poll` between
/// asks. Returns the last answer: an operation still running when the wait runs out is answered
/// as it is now, which is not a failure, and nothing is cancelled.
fn wait_for(
    mut ask: impl FnMut() -> Result<serde_json::Value, Response>,
    wait: Duration,
    poll: Duration,
    mut sleep: impl FnMut(Duration),
) -> Result<serde_json::Value, Response> {
    let running = serde_json::to_value(OperationState::Running).ok();
    // A wait too long for the clock to reach has no end.
    let deadline = Instant::now().checked_add(wait);
    loop {
        let answer = ask()?;
        let left = deadline.map_or(Duration::MAX, |deadline| {
            deadline.saturating_duration_since(Instant::now())
        });
        if answer.pointer("/data/operation/state") != running.as_ref() || left.is_zero() {
            return Ok(answer);
        }
        sleep(poll.min(left));
    }
}

/// Sends `command` to the owner of `dir`'s state on `flavor` and returns its answer, a JSON
/// object with `ok` and `backend` (added when the owner left it out). The error is the failure
/// to report instead.
pub(crate) fn request(
    dir: &Path,
    flavor: Flavor,
    command: Command,
) -> Result<serde_json::Value, Response> {
    let fail = |code, message: String| Response::failure(Some(flavor), code, Some(message));
    let file = endpoint_file(dir, flavor);
    let not_running = || {
        fail(
            Code::NotRunning,
            format!(
                "no Colab Playground on the {} backend owns {}",
                kind_name(flavor),
                dir.display()
            ),
        )
    };
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(not_running()),
        Err(error) => {
            return Err(fail(
                Code::ConnectionFailed,
                format!("{}: {error}", file.display()),
            ));
        }
    };
    let endpoint: Endpoint = serde_json::from_str(&text).map_err(|error| {
        fail(
            Code::ConnectionFailed,
            format!("{}: {error}", file.display()),
        )
    })?;
    if endpoint.backend != flavor {
        return Err(not_running());
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|error| {
        // Nobody listens on the port: the owner that wrote the file ended without removing it.
        // (The kernel completes a loopback connection to a listener before it is accepted, so
        // a live owner does not time out here.)
        match error.kind() {
            io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut => not_running(),
            _ => fail(Code::ConnectionFailed, error.to_string()),
        }
    })?;
    let exchange = || -> io::Result<String> {
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        let request = Request {
            v: PROTOCOL_VERSION,
            token: endpoint.token.clone(),
            backend: flavor,
            command,
        };
        let mut text = serde_json::to_string(&request)?;
        text.push('\n');
        let mut writer = &stream;
        writer.write_all(text.as_bytes())?;
        writer.flush()?;
        let mut answer = String::new();
        BufReader::new((&stream).take(MAX_RESPONSE_BYTES)).read_line(&mut answer)?;
        Ok(answer)
    };
    let answer = exchange().map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock || error.kind() == io::ErrorKind::TimedOut {
            fail(Code::Timeout, error.to_string())
        } else {
            fail(Code::ConnectionFailed, error.to_string())
        }
    })?;
    let bad = || {
        fail(
            Code::BadResponse,
            format!("port {} did not answer as Colab Playground", endpoint.port),
        )
    };
    let mut answer: serde_json::Value = serde_json::from_str(answer.trim()).map_err(|_| bad())?;
    let object = answer.as_object_mut().ok_or_else(bad)?;
    if !object.get("ok").is_some_and(serde_json::Value::is_boolean) {
        return Err(bad());
    }
    object
        .entry("backend")
        .or_insert_with(|| serde_json::json!(flavor));
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };

    use colab_playground_core::{backend::BackendKind as Flavor, sessions::Accelerator};

    use super::{
        COMMANDS, CtlArgs, CtlError, from_here, parse_args, request, run, takes, usage, wait_for,
    };
    use crate::{
        backend::{BackendError, Build},
        control::{
            CancelArgs, CloseForwardArgs, Code, Command, ExtendArgs, ForwardArgs, OperationArgs,
            RefreshArgs, Response, RunPluginArgs, SetAutoStopArgs, StartArgs, StopArgs,
            SwitchAccountArgs, TransferArgs, listen,
        },
    };

    const DEBUG: Build = Build {
        mock: true,
        debug: true,
    };
    /// A release download: no demo data.
    const DOWNLOAD: Build = Build {
        mock: false,
        debug: false,
    };
    /// A debug build without demo data: it starts only with `--real`.
    const DEBUG_WITHOUT_DEMO: Build = Build {
        mock: false,
        debug: true,
    };

    fn parsed(args: &[&str]) -> Result<Option<CtlArgs>, CtlError> {
        parse_args(args, None, DEBUG)
    }

    fn command(args: &[&str]) -> Command {
        parsed(args)
            .expect("a good command line")
            .expect("not --help")
            .command
    }

    #[test]
    fn every_argument_is_checked_before_anything_happens() {
        assert_eq!(
            parse_args(&["status", "--mock"], None, DEBUG),
            Ok(Some(CtlArgs {
                command: Command::Status,
                flavor: Flavor::Mock,
                wait: None,
            }))
        );
        assert_eq!(
            parse_args(&["--real", "sessions"], Some("mock"), DEBUG),
            Ok(Some(CtlArgs {
                command: Command::Sessions,
                flavor: Flavor::Real,
                wait: None,
            }))
        );
        assert_eq!(
            parse_args(&["usage"], Some("real"), DEBUG).map(|args| args.map(|a| a.flavor)),
            Ok(Some(Flavor::Real))
        );
        assert_eq!(
            parse_args(&["accounts"], None, DEBUG).map(|args| args.map(|a| a.flavor)),
            Ok(Some(Flavor::Mock)),
            "without a flag or the variable, the build's own default"
        );
        assert_eq!(
            parse_args(&["accounts"], None, DOWNLOAD).map(|args| args.map(|a| a.flavor)),
            Ok(Some(Flavor::Real))
        );
        assert_eq!(
            parse_args(&["status", "--mock"], None, DOWNLOAD),
            Err(CtlError::Backend(BackendError::NoDemoData("--mock".into()))),
            "a build without demo data has no copy on it to ask"
        );
        assert_eq!(
            parse_args(&["status", "--mok"], None, DEBUG),
            Err(CtlError::UnknownArgument("--mok".into())),
            "a typo of --mock is not ignored"
        );
        assert_eq!(
            parse_args(&["activate"], None, DEBUG),
            Err(CtlError::UnknownArgument("activate".into())),
            "bringing the window forward is the second launch's, not ctl's"
        );
        assert_eq!(
            parse_args(
                &["--mock", "--mock-scenario", "single", "status"],
                None,
                DEBUG
            ),
            Err(CtlError::UnknownArgument("--mock-scenario".into())),
            "ctl starts no simulation"
        );
        assert_eq!(
            parse_args(&["status", "usage"], None, DEBUG),
            Err(CtlError::TwoCommands("status", "usage"))
        );
        assert_eq!(
            parse_args(&["--mock"], None, DEBUG),
            Err(CtlError::MissingCommand)
        );
        assert_eq!(
            parse_args(&["status", "--mock", "--real"], None, DEBUG),
            Err(CtlError::Backend(BackendError::ConflictingFlags))
        );
        assert_eq!(
            parse_args(&["status"], Some("fake"), DEBUG),
            Err(CtlError::Backend(BackendError::InvalidEnv("fake".into())))
        );
        assert_eq!(parse_args(&["--help"], None, DEBUG), Ok(None));
        assert_eq!(
            parse_args(&["--help", "--bogus"], None, DEBUG),
            Err(CtlError::UnknownArgument("--bogus".into()))
        );
    }

    #[test]
    fn help_needs_no_backend_in_any_build() {
        for build in [DEBUG, DOWNLOAD, DEBUG_WITHOUT_DEMO] {
            assert_eq!(parse_args(&["--help"], None, build), Ok(None), "{build:?}");
            assert_eq!(
                parse_args(&["-h", "stop"], None, build),
                Ok(None),
                "{build:?}"
            );
        }
        assert_eq!(
            parse_args(&["status"], None, DEBUG_WITHOUT_DEMO),
            Err(CtlError::Backend(BackendError::NoDefault)),
            "a command still needs a backend it may ask"
        );
        assert_eq!(
            parse_args(&["--help", "--bogus"], None, DEBUG_WITHOUT_DEMO),
            Err(CtlError::UnknownArgument("--bogus".into())),
            "an unknown argument is still an error"
        );
    }

    #[test]
    fn the_changing_commands_take_their_own_arguments() {
        assert_eq!(
            command(&["start"]),
            Command::Start(StartArgs::default()),
            "a preview of the Defaults' hardware under a made-up name"
        );
        assert_eq!(
            command(&["start", "--hardware", "t4", "--name=train-1", "--yes"]),
            Command::Start(StartArgs {
                accelerator: Some(Accelerator::T4),
                name: Some("train-1".into()),
                yes: true,
            })
        );
        assert_eq!(
            command(&["start", "--hardware=cpu"]),
            Command::Start(StartArgs {
                accelerator: Some(Accelerator::None),
                ..StartArgs::default()
            })
        );
        assert_eq!(
            command(&[
                "stop",
                "m-mock-1f2e",
                "--account",
                "lin@example.com",
                "--yes"
            ]),
            Command::Stop(StopArgs {
                runtime: "m-mock-1f2e".into(),
                account: Some("lin@example.com".into()),
                yes: true,
            })
        );
        // A name the Colab CLI took can start with `-`; after `--`, not even `--real` is a flag.
        assert_eq!(
            command(&["stop", "--yes", "--", "-train"]),
            Command::Stop(StopArgs {
                runtime: "-train".into(),
                account: None,
                yes: true,
            })
        );
        assert_eq!(
            parse_args(&["stop", "--", "--real"], None, DEBUG),
            Ok(Some(CtlArgs {
                command: Command::Stop(StopArgs {
                    runtime: "--real".into(),
                    account: None,
                    yes: false,
                }),
                flavor: Flavor::Mock,
                wait: None,
            }))
        );
        assert_eq!(
            command(&["cancel", "1a2b3c4d-1"]),
            Command::Cancel(CancelArgs {
                id: "1a2b3c4d-1".into(),
                yes: false,
            })
        );
        let waiting = parsed(&["operation", "1a2b3c4d-1", "--wait", "2.5"])
            .expect("a good command line")
            .expect("not --help");
        assert_eq!(
            waiting.command,
            Command::Operation(OperationArgs {
                id: "1a2b3c4d-1".into()
            })
        );
        assert_eq!(waiting.wait, Some(Duration::from_millis(2500)));

        let invalid = |flag: &'static str, value: &str| matches!(parsed(&["start", flag, value]), Err(CtlError::InvalidValue { flag: f, .. }) if f == flag);
        assert!(invalid("--hardware", "B200"));
        assert!(invalid("--name", "-dash-first"));
        assert!(invalid("--name", "has space"));
        assert!(matches!(
            parsed(&["operation", "x", "--wait", "-1"]),
            Err(CtlError::InvalidValue { flag: "--wait", .. })
        ));
        assert_eq!(
            parsed(&["start", "--name", "--real"]),
            Err(CtlError::MissingValue("--name")),
            "a flag is never taken for a value, so it cannot pick the backend either"
        );
        assert_eq!(
            parsed(&["start", "--name"]),
            Err(CtlError::MissingValue("--name"))
        );
        assert_eq!(
            parsed(&["status", "--yes"]),
            Err(CtlError::NotForCommand {
                flag: "--yes",
                command: "status"
            })
        );
        assert_eq!(
            parsed(&["operation", "x", "--yes"]),
            Err(CtlError::NotForCommand {
                flag: "--yes",
                command: "operation"
            }),
            "reading an operation changes nothing"
        );
        assert_eq!(
            parsed(&["start", "--wait", "5"]),
            Err(CtlError::NotForCommand {
                flag: "--wait",
                command: "start"
            })
        );
        assert!(matches!(
            parsed(&["stop", "--yes"]),
            Err(CtlError::MissingTarget {
                command: "stop",
                ..
            })
        ));
        assert_eq!(
            parsed(&["stop", "a100-7f3a", "t4-91c2"]),
            Err(CtlError::UnknownArgument("t4-91c2".into())),
            "one runtime at a time"
        );
        assert_eq!(
            parsed(&["--yes=1", "start"]),
            Err(CtlError::UnknownArgument("--yes=1".into()))
        );
    }

    #[test]
    fn extending_and_forwarding_take_their_own_arguments() {
        assert_eq!(
            command(&["extend", "a100-7f3a", "--account=ada@example.com", "--yes"]),
            Command::Extend(ExtendArgs {
                runtime: "a100-7f3a".into(),
                account: Some("ada@example.com".into()),
                yes: true,
            })
        );
        assert_eq!(
            command(&["forward", "a100-7f3a"]),
            Command::Forward(ForwardArgs {
                runtime: "a100-7f3a".into(),
                account: None,
                remote_port: None,
                local_port: None,
                health_path: None,
                yes: false,
            }),
            "the ports are the app's to fill in, as its dialog does"
        );
        assert_eq!(
            command(&[
                "forward",
                "t4-91c2",
                "--port",
                "7860",
                "--local-port=17860",
                "--health",
                "/health",
                "--yes"
            ]),
            Command::Forward(ForwardArgs {
                runtime: "t4-91c2".into(),
                account: None,
                remote_port: Some(7860),
                local_port: Some(17860),
                health_path: Some("/health".into()),
                yes: true,
            })
        );
        assert!(
            matches!(command(&["forward", "close"]), Command::Forward(args) if args.runtime == "close"),
            "a runtime may be called close"
        );
        assert_eq!(
            command(&["close-forward", "8000"]),
            Command::CloseForward(CloseForwardArgs {
                local_port: 8000,
                yes: false,
            })
        );

        let invalid = |flag: &'static str, value: &str| matches!(parsed(&["forward", "a100-7f3a", flag, value]), Err(CtlError::InvalidValue { flag: f, .. }) if f == flag);
        assert!(
            invalid("--port", "8080"),
            "the runtime's port 8080 is Colab's"
        );
        assert!(invalid("--port", "0"));
        assert!(invalid("--port", "65536"));
        assert!(invalid("--local-port", "http"));
        assert!(invalid("--health", "health"));
        assert!(invalid("--health", "/a b"));
        assert!(matches!(
            parsed(&["close-forward", "localhost:8000"]),
            Err(CtlError::InvalidValue {
                flag: "close-forward",
                ..
            })
        ));
        assert_eq!(
            parsed(&["extend", "a100-7f3a", "--port", "8000"]),
            Err(CtlError::NotForCommand {
                flag: "--port",
                command: "extend"
            })
        );
        assert_eq!(
            parsed(&["close-forward", "8000", "--account", "lin@example.com"]),
            Err(CtlError::NotForCommand {
                flag: "--account",
                command: "close-forward"
            }),
            "a port of this computer belongs to no account"
        );
        for command in ["extend", "forward", "close-forward"] {
            assert!(
                matches!(parsed(&[command, "--yes"]), Err(CtlError::MissingTarget { command: c, .. }) if c == command),
                "{command}"
            );
        }
    }

    #[test]
    fn refreshing_switching_and_setting_an_auto_stop_take_their_own_arguments() {
        assert_eq!(
            command(&["refresh"]),
            Command::Refresh(RefreshArgs { yes: false }),
            "a preview of what a refresh fetches and checks"
        );
        assert_eq!(
            command(&["refresh", "--yes"]),
            Command::Refresh(RefreshArgs { yes: true })
        );
        assert_eq!(
            command(&["switch-account", "lin@example.com", "--yes"]),
            Command::SwitchAccount(SwitchAccountArgs {
                account: "lin@example.com".into(),
                yes: true,
            })
        );
        assert_eq!(
            command(&["set-auto-stop", "t4-91c2", "--account=ada@example.com"]),
            Command::SetAutoStop(SetAutoStopArgs {
                runtime: "t4-91c2".into(),
                account: Some("ada@example.com".into()),
                yes: false,
            })
        );
        assert_eq!(
            parsed(&["refresh", "lin@example.com"]),
            Err(CtlError::UnknownArgument("lin@example.com".into())),
            "a refresh covers every saved account"
        );
        assert_eq!(
            parsed(&["switch-account", "--account", "lin@example.com"]),
            Err(CtlError::NotForCommand {
                flag: "--account",
                command: "switch-account"
            }),
            "the account to switch to is the command's own argument"
        );
        assert_eq!(
            parsed(&["set-auto-stop", "t4-91c2", "--in", "600"]),
            Err(CtlError::UnknownArgument("--in".into())),
            "the time is the runtime limit, which only the window sets"
        );
        assert_eq!(
            parsed(&["refresh", "--account", "lin@example.com"]),
            Err(CtlError::NotForCommand {
                flag: "--account",
                command: "refresh"
            })
        );
        for command in ["set-auto-stop", "switch-account"] {
            assert!(
                matches!(parsed(&[command, "--yes"]), Err(CtlError::MissingTarget { command: c, .. }) if c == command),
                "{command}"
            );
        }
    }

    /// Answers like the owner about an operation, in turn from `states`, the last one for good.
    fn owner_answer(states: &[&str], asked: &Cell<usize>) -> serde_json::Value {
        let state = states[asked.get().min(states.len() - 1)];
        asked.set(asked.get() + 1);
        serde_json::json!({
            "ok": true,
            "backend": "mock",
            "data": { "operation": { "id": "x-1", "state": state } }
        })
    }

    #[test]
    fn a_wait_ends_with_the_operation() {
        let asked = Cell::new(0);
        let slept = Cell::new(Duration::ZERO);
        let answer = wait_for(
            || Ok(owner_answer(&["running", "running", "succeeded"], &asked)),
            Duration::from_secs(60),
            Duration::from_millis(500),
            |by| slept.set(slept.get() + by),
        )
        .expect("answered");
        assert_eq!(answer["data"]["operation"]["state"], "succeeded");
        assert_eq!(asked.get(), 3);
        assert_eq!(slept.get(), Duration::from_secs(1));

        let asked = Cell::new(0);
        let endless = wait_for(
            || Ok(owner_answer(&["running", "cancelled"], &asked)),
            Duration::MAX,
            Duration::from_millis(500),
            |_| {},
        )
        .expect("answered");
        assert_eq!(
            endless["data"]["operation"]["state"], "cancelled",
            "a wait longer than the clock reaches waits for the end"
        );

        let refused = wait_for(
            || {
                Err(Response::failure(
                    Some(Flavor::Mock),
                    Code::UnknownOperation,
                    None,
                ))
            },
            Duration::from_secs(60),
            Duration::from_millis(500),
            |_| panic!("an unknown id is not waited for"),
        )
        .expect_err("refused");
        assert_eq!(refused.code(), Some(Code::UnknownOperation));
    }

    #[test]
    fn a_wait_that_runs_out_answers_with_the_operation_still_running() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        listen(dir.path(), Flavor::Mock, move |_| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Response::success(
                Flavor::Mock,
                serde_json::json!({ "operation": { "id": "x-1", "state": "running" } }),
            )
        })
        .expect("listens");
        let wait = Duration::from_millis(300);
        let started = Instant::now();
        let ask = || {
            request(
                dir.path(),
                Flavor::Mock,
                Command::Operation(OperationArgs { id: "x-1".into() }),
            )
        };
        let answer = wait_for(ask, wait, Duration::from_millis(50), std::thread::sleep)
            .expect("an answer, not a failure");
        assert!(started.elapsed() >= wait, "{:?}", started.elapsed());
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["data"]["operation"]["state"], "running");
        assert!(
            asked.load(std::sync::atomic::Ordering::SeqCst) > 1,
            "asked again while it waited, one short request at a time"
        );
    }

    #[test]
    fn the_usage_shows_what_each_command_takes() {
        // How each command is called, one to a line: a long one goes on below it, indented
        // further, and the commands that take nothing share one line.
        let usage = usage();
        let mut shown: Vec<String> = Vec::new();
        for line in usage.lines().skip(1) {
            let Some(rest) = line.strip_prefix("  ") else {
                break;
            };
            if rest.starts_with(' ') {
                let entry = shown.last_mut().expect("a command line to go on with");
                entry.push(' ');
                entry.push_str(rest.trim());
            } else if rest.contains(['<', '[', '(']) {
                shown.push(rest.to_owned());
            } else {
                shown.extend(rest.split(" | ").map(str::to_owned));
            }
        }
        let mut listed = Vec::new();
        for entry in &shown {
            let mut words = entry.split_whitespace();
            let command = words.next().expect("a command");
            let words: Vec<&str> = words.collect();
            let target = words
                .first()
                .and_then(|word| word.strip_prefix('<')?.strip_suffix('>'));
            let flags: Vec<&str> = words
                .iter()
                .map(|word| word.trim_start_matches(['[', '(']))
                .filter(|word| word.starts_with("--"))
                .map(|word| word.trim_end_matches([']', ')']))
                .collect();
            let parsed = takes(command);
            assert_eq!(target, parsed.target.map(|(name, _)| name), "{entry}");
            assert_eq!(flags, parsed.flags, "{entry}");
            listed.push(command);
        }
        assert_eq!(listed, COMMANDS, "in the order of COMMANDS");
    }

    #[test]
    fn a_bad_command_line_exits_2_with_the_usage() {
        let outcome = run(&["stauts", "--mock"], None, None);
        assert_eq!(outcome.code, 2);
        let stderr = outcome.stderr.expect("the usage");
        assert!(stderr.contains("unknown argument \"stauts\""), "{stderr}");
        assert!(stderr.contains("usage: colab-playground ctl"), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(&outcome.stdout).expect("JSON");
        assert_eq!(json["ok"], false);
        assert_eq!(json["error"]["code"], "invalid_arguments");

        let help = run(&["--help"], None, None);
        assert_eq!(help.code, 0);
        assert!(help.stdout.starts_with("usage: colab-playground ctl"));
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_that_is_not_text_is_a_bad_command_line_too() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let (exec, runtime) = (OsStr::new("exec"), OsStr::new("t4-91c2"));
        for args in [
            vec![
                exec,
                runtime,
                OsStr::new("--file"),
                OsStr::from_bytes(b"/tmp/\xffjob.py"),
            ],
            vec![exec, runtime, OsStr::from_bytes(b"--file=/tmp/\xffjob.py")],
        ] {
            let outcome = run(&args, None, None);
            assert_eq!(outcome.code, 2, "never a panic");
            let json: serde_json::Value = serde_json::from_str(&outcome.stdout).expect("JSON");
            assert_eq!(json["error"]["code"], "invalid_arguments");
            let message = json["error"]["message"].as_str().expect("why");
            assert!(message.contains("--file -"), "{message}");
        }
    }

    // On demo data, which only a build with it can ask for: never the real backend's folder.
    #[cfg(feature = "mock")]
    #[test]
    fn with_no_owner_ctl_says_so_and_fails() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let outcome = run(
            &["status", "--mock"],
            None,
            Some(dir.path().as_os_str().to_owned()),
        );
        assert_eq!(outcome.code, 1);
        assert_eq!(outcome.stderr, None);
        let json: serde_json::Value = serde_json::from_str(&outcome.stdout).expect("JSON");
        assert_eq!(json["ok"], false);
        assert_eq!(json["backend"], "mock");
        assert_eq!(json["error"]["code"], "not_running");
        assert!(
            !dir.path().join("control-mock.lock").exists(),
            "ctl takes no lock"
        );
    }

    #[test]
    fn copying_a_file_takes_both_paths_and_finds_its_own_from_the_current_folder() {
        assert_eq!(
            command(&["upload", "t4-91c2", "--file", "data/in.csv"]),
            Command::Upload(TransferArgs {
                runtime: "t4-91c2".into(),
                account: None,
                file: "data/in.csv".into(),
                to: None,
                overwrite: false,
                yes: false,
            })
        );
        let mut download = command(&[
            "download",
            "t4-91c2",
            "--file=/content/out.csv",
            "--to",
            "out/",
            "--overwrite",
            "--account=ada@example.com",
            "--yes",
        ]);
        assert_eq!(
            download,
            Command::Download(TransferArgs {
                runtime: "t4-91c2".into(),
                account: Some("ada@example.com".into()),
                file: "/content/out.csv".into(),
                to: Some("out/".into()),
                overwrite: true,
                yes: true,
            })
        );
        assert!(matches!(
            parsed(&["upload", "t4-91c2", "--yes"]),
            Err(CtlError::MissingTarget {
                command: "upload",
                ..
            })
        ));
        assert!(matches!(
            parsed(&["upload", "t4-91c2", "--file="]),
            Err(CtlError::InvalidValue { flag: "--file", .. })
        ));

        let here = std::env::current_dir().expect("a current folder");
        let placed = |path: &str| std::path::PathBuf::from(from_here(path).expect("a path"));
        assert_eq!(placed("in.csv"), here.join("in.csv"));
        assert_eq!(placed(""), here);
        let elsewhere = here.join("x").to_string_lossy().into_owned();
        assert_eq!(placed(&elsewhere), here.join("x"));
        download.place_local(from_here).expect("a path");
        let Command::Download(args) = download else {
            panic!("still a download");
        };
        assert_eq!(args.file, "/content/out.csv", "the runtime's path stays");
        let to = args.to.expect("a path here");
        assert!(
            std::path::Path::new(&to).is_absolute() && to.ends_with(std::path::is_separator),
            "{to} still says that it names a folder"
        );
    }

    #[test]
    fn running_a_plugin_takes_its_inputs_and_where_to_run() {
        let inputs = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(id, value)| ((*id).to_owned(), (*value).to_owned()))
                .collect()
        };
        assert_eq!(command(&["plugins"]), Command::Plugins);
        assert_eq!(
            command(&["run-plugin", "llama-cpp"]),
            Command::RunPlugin(RunPluginArgs {
                plugin: "llama-cpp".into(),
                ..RunPluginArgs::default()
            }),
            "a preview: the app says which input is missing"
        );
        assert_eq!(
            command(&[
                "run-plugin",
                "llama-cpp",
                "--input",
                "repo=unsloth/Qwen3-0.6B-GGUF",
                "--input=extra_args=--temp=0.6",
                "--input",
                "quant=",
                "--hardware",
                "l4",
                "--name=chat-1",
                "--yes"
            ]),
            Command::RunPlugin(RunPluginArgs {
                plugin: "llama-cpp".into(),
                inputs: inputs(&[
                    ("repo", "unsloth/Qwen3-0.6B-GGUF"),
                    ("extra_args", "--temp=0.6"),
                    ("quant", ""),
                ]),
                accelerator: Some(Accelerator::L4),
                name: Some("chat-1".into()),
                yes: true,
                ..RunPluginArgs::default()
            }),
            "only the first = ends the id"
        );
        assert_eq!(
            command(&[
                "run-plugin",
                "notebook-job",
                "--runtime",
                "t4-91c2",
                "--account",
                "ada@example.com"
            ]),
            Command::RunPlugin(RunPluginArgs {
                plugin: "notebook-job".into(),
                runtime: Some("t4-91c2".into()),
                account: Some("ada@example.com".into()),
                ..RunPluginArgs::default()
            })
        );

        for (args, refused) in [
            (vec!["--input", "port"], "--input \"port\" is not"),
            (vec!["--input", "=8001"], "--input \"=8001\" is not"),
            (
                vec!["--input", "port=1", "--input", "port=2"],
                "--input gives \"port\" more than once",
            ),
            (
                vec!["--secret", "api_key", "--secret", "api_key"],
                "--secret gives \"api_key\" more than once",
            ),
            (vec!["--secret"], "--secret needs a value"),
            (
                vec!["--runtime", "t4-91c2", "--hardware", "T4"],
                "give --runtime or --hardware, not both",
            ),
            (
                vec!["--runtime", "t4-91c2", "--name", "chat-1"],
                "give --runtime or --name, not both",
            ),
            (
                vec!["--account", "ada@example.com"],
                "--account goes with --runtime",
            ),
            (vec!["--hardware", "B200"], "--hardware \"B200\" is not"),
            (vec!["--drive"], "unknown argument \"--drive\""),
        ] {
            let line: Vec<&str> = ["run-plugin", "llama-cpp"]
                .into_iter()
                .chain(args)
                .collect();
            let error = parsed(&line).expect_err("refused").to_string();
            assert!(error.contains(refused), "{line:?}: {error}");
        }
        assert!(matches!(
            parsed(&["run-plugin", "--yes"]),
            Err(CtlError::MissingTarget {
                command: "run-plugin",
                ..
            })
        ));
        assert_eq!(
            parsed(&["start", "--input", "port=8001"]),
            Err(CtlError::NotForCommand {
                flag: "--input",
                command: "start"
            })
        );
    }

    #[test]
    fn secrets_come_one_to_a_line_and_are_never_shown() {
        use super::{MAX_SECRETS_BYTES, Secret, read_secrets};

        let read = |ids: &[&str], text: &[u8]| read_secrets(ids, text);
        let one = read(&["api_key"], b"sk-1\r\n").expect("one line");
        assert_eq!(one["api_key"], Secret::new("sk-1"));
        let two = read(&["api_key", "hf_token"], b" sk-1 \nhf-2").expect("two lines");
        assert_eq!(two["api_key"], Secret::new("sk-1"), "as the form trims it");
        assert_eq!(
            two["hf_token"],
            Secret::new("hf-2"),
            "in the order of the ids"
        );
        let shown = format!("{two:?}");
        assert!(
            !shown.contains("sk-1") && !shown.contains("hf-2"),
            "{shown}"
        );

        for (ids, text) in [
            (vec!["api_key"], b"".to_vec()),
            (vec!["api_key"], b"\n\n".to_vec()),
            (vec!["api_key"], b"sk-1\nsk-2\n".to_vec()),
            (vec!["api_key", "hf_token"], b"sk-1\n".to_vec()),
            (vec!["api_key", "hf_token"], b"\nsk-1\n".to_vec()),
            (vec!["api_key"], b"sk-1\xff".to_vec()),
            (vec!["api_key"], [b's'; MAX_SECRETS_BYTES + 1].to_vec()),
        ] {
            let error = read(&ids, &text).expect_err("refused").to_string();
            assert!(error.contains("--secret"), "{error}");
            assert!(
                !error.contains("sk-"),
                "says why, never what was read: {error}"
            );
        }
    }

    #[test]
    fn running_code_takes_it_from_one_place_once_the_rest_checks_out() {
        use std::fs;

        use colab_playground_core::backend::CodeLanguage;

        use super::{CODE, ExecArgs, MAX_CODE_BYTES, RUNTIME};

        assert_eq!(
            command(&["exec", "t4-91c2", "--code", "print(1)"]),
            Command::Exec(ExecArgs {
                runtime: "t4-91c2".into(),
                account: None,
                language: CodeLanguage::Python,
                code: "print(1)".into(),
                yes: false,
            }),
            "a preview of where it would run"
        );
        let dir = tempfile::tempdir().expect("a temp dir");
        let script = dir.path().join("job.sh");
        fs::write(&script, "nvidia-smi\n").expect("written");
        let path = script.to_str().expect("a UTF-8 path");
        assert_eq!(
            command(&[
                "exec",
                "t4-91c2",
                "--file",
                path,
                "--bash",
                "--account=ada@example.com",
                "--yes"
            ]),
            Command::Exec(ExecArgs {
                runtime: "t4-91c2".into(),
                account: Some("ada@example.com".into()),
                language: CodeLanguage::Bash,
                code: "nvidia-smi\n".into(),
                yes: true,
            })
        );
        // A name from the Colab CLI that starts with `-` goes after `--`, the flags before it.
        assert_eq!(
            command(&["exec", "--code", "print(1)", "--", "-train"]),
            Command::Exec(ExecArgs {
                runtime: "-train".into(),
                account: None,
                language: CodeLanguage::Python,
                code: "print(1)".into(),
                yes: false,
            })
        );
        assert_eq!(
            parsed(&["exec", "t4-91c2", "--code", "ls", "--file", path]),
            Err(CtlError::BothGiven("--code", "--file"))
        );
        assert!(matches!(
            parsed(&["exec", "t4-91c2", "--yes"]),
            Err(CtlError::MissingTarget {
                command: "exec",
                what: CODE
            })
        ));
        assert!(matches!(
            parsed(&["exec", "--code", "print(1)"]),
            Err(CtlError::MissingTarget {
                command: "exec",
                what: RUNTIME
            })
        ));
        assert_eq!(
            parsed(&["exec", "t4-91c2", "--file", "/no/such/file", "--help"]),
            Ok(None),
            "the usage reads no file"
        );
        assert_eq!(
            parsed(&[
                "exec",
                "t4-91c2",
                "--file",
                "/no/such/file",
                "--mock",
                "--real"
            ]),
            Err(CtlError::Backend(BackendError::ConflictingFlags)),
            "a backend that cannot be chosen is refused before the code is read"
        );
        assert_eq!(
            parse_args(
                &["exec", "t4-91c2", "--file", "/no/such/file"],
                Some("fake"),
                DEBUG
            ),
            Err(CtlError::Backend(BackendError::InvalidEnv("fake".into())))
        );
        assert_eq!(
            parsed(&["forward", "t4-91c2", "--bash"]),
            Err(CtlError::NotForCommand {
                flag: "--bash",
                command: "forward"
            })
        );
        assert_eq!(
            parsed(&["exec", "t4-91c2", "--code", "ls", "--port", "8000"]),
            Err(CtlError::NotForCommand {
                flag: "--port",
                command: "exec"
            })
        );

        let unusable = |args: &[&str]| match parsed(args) {
            Err(CtlError::UnusableCode { source, reason }) => format!("{source}: {reason}"),
            other => panic!("{args:?} gave {other:?}"),
        };
        assert_eq!(
            unusable(&["exec", "t4-91c2", "--code", " \n"]),
            "--code: no code to run"
        );
        fs::write(&script, [0xff, 0xfe, b'\n']).expect("written");
        assert_eq!(
            unusable(&["exec", "t4-91c2", "--file", path]),
            format!("--file {path}: not UTF-8 text")
        );
        fs::write(&script, vec![b'#'; MAX_CODE_BYTES + 1]).expect("written");
        assert!(unusable(&["exec", "t4-91c2", "--file", path]).contains("more than the"));
        fs::write(&script, vec![b'#'; MAX_CODE_BYTES]).expect("written");
        assert!(
            matches!(command(&["exec", "t4-91c2", "--file", path]), Command::Exec(args) if args.code.len() == MAX_CODE_BYTES)
        );
        assert!(
            unusable(&["exec", "t4-91c2", "--file", "/no/such/file"])
                .starts_with("--file /no/such/file: ")
        );
    }
}
