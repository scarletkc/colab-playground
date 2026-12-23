# Control from the command line

`colab-playground ctl` lets a script or an AI agent read what the running app shows, and start,
stop and extend runtimes, forward their ports, run code and plugins on them, copy files to and
from them, refresh what the app shows and switch accounts through it, so the window shows what
they do as it happens. It asks the running app and does nothing on its own: it never starts the
app, signs in or runs `colab`.

1. Turn it on in Settings → Command line → "Allow control from the command line". It is off until
   you do, and while it is off every command answers `control_off`. On its own it lets programs
   read, not change anything.
2. To let them change things too, also turn on "Also allow changes" below it: starting, stopping
   and extending runtimes, setting an auto-stop on one that has none, opening and closing port
   forwards, running code and plugins on runtimes, copying files to and from runtimes, refreshing
   the usage (with the cost-guard round that comes with it) and switching between saved accounts.
   A runtime started or extended this way uses compute units like any other, code or a plugin run
   this way can change anything on its runtime, and `ctl` can copy any file on this computer that
   you can read. Until you do, every command that takes `--yes` answers `changes_off`; turning the
   first switch off turns this one off as well.
3. Call the program you start the app with, followed by `ctl`: "Program to run", below the two
   switches, shows its path and copies it. The app does not add it to `PATH`, so in these
   examples `colab-playground` stands for that path (from source, use
   `cargo run -p colab-playground -- ctl status`). A path with spaces, as the macOS one has, goes
   in double quotes, and in PowerShell after `&` (`& "C:\Users\Jane Doe\…" ctl status`):

   ```sh
   colab-playground ctl status      # what the app shows at a glance, and what it is busy with
   colab-playground ctl accounts    # the saved accounts and the active one
   colab-playground ctl sessions    # the runtimes on every saved account
   colab-playground ctl usage       # compute units per account and in total
   colab-playground ctl plugins     # the plugins, and the inputs each one takes
   colab-playground ctl start --hardware T4         # what a start would do; --yes starts it
   colab-playground ctl stop a100-7f3a              # what a stop would do; --yes stops it
   colab-playground ctl extend a100-7f3a            # what an extension would do; --yes extends
   colab-playground ctl forward a100-7f3a --port 8000   # what a forward would do; --yes opens it
   colab-playground ctl close-forward 8000 --yes    # close the forward on localhost:8000
   colab-playground ctl set-auto-stop a100-7f3a     # what auto-stop it would set; --yes sets it
   colab-playground ctl exec a100-7f3a --file train.py  # what running it would do; --yes runs it
   colab-playground ctl run-plugin llama-cpp --input repo=unsloth/Qwen3-0.6B-GGUF  # what the run would do; --yes runs it
   colab-playground ctl upload a100-7f3a --file data.csv     # what the copy would do; --yes copies it to /content
   colab-playground ctl download a100-7f3a --file model.pt   # what the copy would do; --yes copies it to this folder
   colab-playground ctl refresh                     # what a refresh would fetch; --yes refreshes
   colab-playground ctl switch-account lin@example.com  # what a switch would affect; --yes switches
   colab-playground ctl operation <id> --wait 600   # follow a change until it ends
   colab-playground ctl cancel <id> --yes           # cancel a start or a copy, or stop code or a plugin
   ```

- **Which app it asks:** the one on the backend the app itself would pick: `--mock` or `--real`,
  else `COLAB_PLAYGROUND_BACKEND`, else the build's default (real for a release build, demo data
  for a debug build). For demo data it asks the copy that uses the same
  `COLAB_PLAYGROUND_CONFIG_DIR`. A command never reaches a copy on the other backend.
- **Output:** one line of JSON on standard output, also when it is piped or written to a file:
  `{"ok": true, "backend": "mock", "data": {…}}`, or
  `{"ok": false, "backend": "mock", "error": {"code": "…", "message": "…"}}`. `backend` names the
  copy that answered, or the one `ctl` looked for when none did; only a wrong command line has
  none. The field names and codes stay as they are; a `message` is for people and may change
  (`control_off`'s and `changes_off`'s are in the app's language, the others are in English).
- **Exit code:** 0 when the app answered (also when the operation it reports failed, or a wait ran
  out), 1 when it refused or nothing answered, 2 for a wrong command line (the usage goes to
  standard error). `ctl --help` prints the usage.
- **On Windows**, the downloaded program is a windowed one, so a shell you type into does not wait
  for it: the prompt comes back before the answer is printed, and the exit code is lost. A script
  or an agent that reads the output through a pipe or a file is not affected; at the prompt, add
  `| Out-String` in PowerShell to wait for the answer.

| Code | Meaning |
| --- | --- |
| `invalid_arguments` | The command line was wrong. |
| `not_running` | No copy of the app runs on that backend (for demo data: with that config folder). |
| `control_off` | Control from the command line is turned off; the message says where to turn it on. |
| `changes_off` | Changes from the command line are turned off; the message says where to turn them on. |
| `quitting` | The app is closing, or restarting into an update (also while it asks whether to quit, or downloads an update). Ask again in a moment. |
| `timeout` | The app did not answer in time. It leaves undone a request nobody waits for any more, so a change asked this way almost never still happens; after a `start --yes` that ended like this, look at `sessions` before asking again. |
| `not_ready` | What the command needs is still loading (the accounts, the runtime list, the plugins), or could not be loaded; the message says which. |
| `no_active_account` | No account is active: none is signed in, the CLI is not set up, or it is signed in to an account the app has not saved. `switch-account` makes a saved account the active one. |
| `account_changing` | An account is being added, switched or removed in the window; for `start`, `extend`, `set-auto-stop`, `forward`, `exec`, `run-plugin`, `upload`, `download` and `switch-account`, also while the switch or sign-in dialog is open there, and for `switch-account` the removal dialog too. |
| `form_open` | The New session dialog is open in the window with what was entered there (the form, or a start that failed or was cancelled); it is left alone until it is started or closed there. For `switch-account`, also while the forward dialog or the confirmation to cancel an auto-stop is open: each acts on the active account. |
| `session_limit_reached` | The active account has as many runtimes as this app starts per account (Settings → Defaults); the message names them. |
| `no_such_runtime`, `ambiguous_runtime` | `stop`, `extend`, `set-auto-stop`, `forward`, `exec`, `run-plugin`, `upload` or `download` named no listed runtime, or more than one. |
| `already_stopping` | That runtime is being stopped already. |
| `account_not_active` | `extend`, `set-auto-stop`, `forward`, `exec`, `run-plugin`, `upload` and `download` act only on runtimes of the active account, as the window does; `switch-account` changes it. |
| `no_auto_stop` | `extend` named a runtime without an auto-stop: one opened in the browser or another tool, or one whose auto-stop is off because it was started without one or cancelled (`set-auto-stop` gives one to a runtime this app started). |
| `has_auto_stop` | `set-auto-stop` named a runtime that has an auto-stop; `extend` moves it. Right after an auto-stop was set it can come as a failed operation instead. |
| `not_managed` | `set-auto-stop` named a runtime this app did not start (opened in the browser or another tool), which has no watchdog of the app's to put an auto-stop on. `run-plugin` named one: the app runs plugins only on runtimes it started, as in the window. |
| `auto_stop_changing` | That runtime's auto-stop is being extended, set or cancelled already. |
| `extension_not_due` | `extend` named a runtime with more time left before its auto-stop than one extension adds; ask again once that much or less is left. Right after an extension it can come as a failed operation instead. |
| `unnamed_runtime` | `forward`, `exec`, `upload` or `download` named a runtime without a session name to reach it by, such as one opened in the browser. For all but `forward`, also one whose session name the app does not pass to the Colab CLI because the app would not have given it, such as one with a space that the CLI took before its account was added. |
| `port_in_use` | Another forward of the app listens on that port of this computer. For `run-plugin`, on one the plugin would be reached at, and no forward to the plugin's own port is open: close that forward, or give the input that sets the port another one. |
| `already_forwarding` | That port of that runtime is being forwarded already. |
| `no_such_forward`, `ambiguous_forward` | `close-forward` named a port that no forward listens on, or one that more than one forward is listed on (close those in the window). |
| `already_closing` | That forward is being closed already. |
| `already_refreshing` | The usage is being fetched already, by the window, its timer or the command line; ask again once `usage` no longer shows `refreshing`. |
| `no_such_account` | `switch-account` named no saved account. |
| `already_active` | `switch-account` named the account that is active already. |
| `start_under_way` | `switch-account` was asked while a runtime is being started or a plugin deployed; as in the window, accounts change only once that has ended or been cancelled. |
| `no_such_plugin` | `run-plugin` named no installed plugin. |
| `plugin_disabled` | `run-plugin` named a plugin that is disabled on the Plugins page. |
| `invalid_input` | An input of `run-plugin` is missing, is not one the plugin has, or has a value it does not take; the message names it, never its value. |
| `plugin_running` | A plugin runs already, from the window or the command line, and the app runs one at a time. Ask again once it is ready or has ended, or cancel it. |
| `unknown_operation` | This run of the app has no operation with that id. |
| `code_limit_reached` | Code runs in 4 operations already, as many as the app follows at once; wait for one to end, or cancel one. |
| `file_not_found`, `not_a_file` | Nothing is at a path on this computer that `upload` or `download` needs (the file to copy, or the folder to copy it to), or what is there is no file, such as a folder. For a path on the runtime, the operation ends `failed` with the error of the same name. |
| `file_exists` | A file is at the destination of a `download` already, and `--overwrite` was not given. For an `upload`, the operation ends `failed` with the error of the same name. |
| `file_not_allowed` | Only from the MCP server: it was started without `--files`, or the path is not in that folder ([Which files](#control-from-an-mcp-client)). |
| `transfer_limit_reached` | 4 files are being copied already, as many as the app copies at once; wait for one to end, or cancel one. |
| `operation_ended`, `not_cancellable` | `cancel` was asked for an operation that has ended, or for one that is not a start, code that runs, a plugin's run or a file's copy. |
| `connection_failed`, `bad_response` | Something other than the app answered, or the connection broke. |
| `unauthorized`, `invalid_request`, `unsupported_version`, `wrong_backend` | The request did not come from this version of `ctl`, for example after an update replaced the program while an older copy still runs. Restart the app. |

## What the answers hold

- **Every `data`:** `now`, the app's clock when it answered. Times are seconds since the Unix
  epoch on that clock, durations are seconds, and compute units are numbers (`cu`).
- **Unknown is never empty or zero.** `accounts`, `sessions`, `usage` and `plugins`, and the parts
  of `status`, carry a `state`: `not_loaded` (not asked for yet, as before the CLI is set up and an
  account saved), `loading`, `ready`, or `failed` with an `error`. Lists and totals are there only when `ready`.
  A total over accounts whose usage is not known says how many it leaves out, and is `null`
  while it knows none. `refreshing` is true while a newer reading is on its way.
- **Errors** inside an answer are `{"kind", "params", "detail", "next_step"}`; `kind` is a stable
  code such as `http`, `auth_required` or `keyring_unavailable`.
- **`status`:** `version`; `backend_error` (the backend could not start); `environment`
  (`cli_installed`, `cli_version`); `accounts` (`saved`, `active` with `id` and `email`,
  `unadopted`: the CLI is signed in to an account the app has not saved); `runtimes` (`running`,
  `unlisted_accounts`); `usage` (as `total` in `usage`); `activity`, a list of
  `installing_cli`, `adding_account`, `switching_account`, `starting_runtime`, `deploying`,
  `running_code`, `copying_files`, `stopping_runtimes` and `updating`.
- **`accounts`:** `accounts` (each with `id`, `email`, `created_at`, `updated_at` and `usage`, the
  last reading saved with it), `active` (an `id`), `active_email`, `has_token` (the CLI is signed
  in), `unadopted`.
- **`sessions`:** `listed_at`; `runtimes`; `unlisted_accounts` (accounts whose runtimes could not
  be listed, with `account`, `email` and `error`: their runtimes are unknown, not absent);
  `guard_error` (the last cost-guard round failed); `ended` (runtimes that ended while the app
  watched, newest first, with `reason` `user` (stopped in the window), `command_line` (by
  `ctl stop`), `guard` with its `concern`, or `vanished`). Each
  runtime has `id` (`account`, `endpoint`, `name`: its session name, `null` when it has none, as
  for one opened in the browser; one the Colab CLI started before its account was added keeps the
  CLI's name as its session name), `label` (the name the window shows it by: for one started with
  the Colab CLI, its name there, which commands take too), `account_email`, `on_active_account`,
  `managed` (started by this app), `accelerator`, `hardware`, `gpu`, `vram_mib`, `high_mem`,
  `region`, `started_at` (for one started with the Colab CLI, when the CLI had it ready; `null`
  for one opened in the browser),
  `estimated_rate_cu_per_hour`, `estimated_spend_cu` (estimates, `≈` in the window),
  `auto_stop_at` (the earliest stop the app or the runtime will make),
  `auto_stop_on_runtime_at` (when the runtime stops itself, also with the app closed; `null`
  when nothing on the runtime does, so the stop holds only while the app runs; it can be a
  little later than `auto_stop_at`), `drive_connected_at` (when the app gave it access to the
  user's Google Drive, for a plugin; `null` when the app did not), `policy` (`max_runtime`, `max_spend_cu`,
  `min_balance_cu`, `idle_timeout`), `stopping`, `warnings` (limits close to being reached),
  `stop_failure` (the cost guard could not stop it: it is still billing) and `tunnels` (each with
  its `spec`, `state` and `healthy`).
- **`usage`:** `error` (the last refresh failed); `total` (`balance_cu`, `rate_cu_per_hour`,
  `runtimes`, `known_accounts`, `unknown_accounts`, `stale`); `accounts`, each with `account`,
  `email`, `active`, `snapshot` (`balance_cu`, `rate_cu_per_hour`, `assignments`, `fetched_at`;
  `null` while not known), `stale` (the window marks it stale: a refresh failed or it is
  old), `eta_secs` (time left at the current rate), `unmanaged_runtimes` (`null`
  when not known), `error` and `history` (recent balances).
- **`plugins`:** `plugins`, each with `id`, `name`, `description`, `version`, `bundled`, `enabled`,
  `inputs` (each with `id`, `type`, `required`, `label`, `help`, `default`, and by type `options`
  or `min` and `max`), `hardware` (what it asks for on a new runtime: `accelerator`,
  `min_vram_mib`, `high_mem`), `needs`, `stages` and `endpoints` (what it serves, each with `kind`,
  `path` and its fixed `port` or the `port_input` that sets it); and `failed`, the plugin folders
  that could not be loaded, each with its `folder` and `error`. Names and texts are in the app's
  language, and what the fields mean is in [PLUGINS.md](PLUGINS.md).

## Changing things

- **A preview first.** The commands that take `--yes` change nothing without it: they answer
  `{"preview": {…}}` with what they would do, from what the window's own confirmation shows, or
  with the code the change would be refused with. With `--yes` they go through the window's own
  steps: the window shows the progress and a notice that the command line asked, quitting counts
  the runtime like any other, and the same limits apply.
- **Refused, not queued.** A change that cannot happen now (an account being switched, the limit
  reached, the app closing, that runtime's auto-stop or forward being changed already, an
  extension that is not due yet, a refresh under way, as much code running as the app follows, as
  many files being copied as it copies at once, a plugin running already) is refused with its
  code, and nothing waits to happen later.
- **`start`** starts a runtime on the active account. `--hardware` is `CPU`, `T4`, `L4`, `G4`,
  `A100`, `H100`, `V5E1` or `V6E1` (any case), `--name` a session name; everything else comes from
  Settings → Defaults, as the New session dialog fills it in. No option changes a limit (the
  runtime limit, spending cap, balance floor, idle stop or session limit): those stay with you in
  the window. A start can begin while others are under way, from the window or the command line,
  each with its own operation, but not under the name of one of them. Without `--name` a name is
  made up. A start after a preview for the same hardware uses the name that preview showed,
  unless another runtime or start took it meanwhile: a preview holds no name, so give `--name`
  when the name matters. The preview holds `account` (`id`, `email`), `name`, `accelerator`,
  `high_mem`,
  `min_vram_mib`, `attempts`, `estimated_rates` (estimates, `≈` in the window: one for each GPU
  memory size the runtime can end up with, as Colab picks an A100's 40 or 80 GB, and one for
  hardware that comes in a single size; each with `vram_gib`, `null` for a single size,
  `cu_per_hour` and `source`, `measured` by the app on this hardware at `measured_at` or
  `published` by other users, both `null` while neither is known), `estimated_rate_cu_per_hour`
  (the highest of them that is known, `null` when none is) with its `rate_source` and
  `rate_measured_at`, `policy` (when it stops on its own:
  `max_runtime`, `max_spend_cu`, `min_balance_cu`, `idle_timeout`) and `session_limit` (`limit`;
  `counted`, the runtimes that count and the starts under way; `allows`; both `null` while the
  runtimes are not listed, and the start is checked again as it begins).
- **`stop <runtime>`** stops a runtime on any saved account and ends its billing. `<runtime>` is a
  session name, a name in the Colab CLI or an endpoint (`id.name`, the `label` of one started with
  the Colab CLI, or `id.endpoint` in `sessions`); a runtime opened in the browser has no name, so
  its endpoint names it. A name that starts with `-` goes after `--`, as in `ctl stop -- -train`.
  A name that two runtimes have is refused: `--account` with an email or account id keeps to one
  account, and an endpoint names one runtime. The preview holds
  `runtime` (as in `sessions`) and `ends`: `billing` and `files` (everything on the runtime is
  wiped), and `port_forwards` when it has any.
- **`extend <runtime>`** moves the auto-stop of a runtime on the active account later by what the
  window's "Extend by …" adds: the runtime limit in Settings → Defaults, or two hours without one.
  No option chooses another amount, and the other limits (spending cap, balance floor, idle stop)
  still apply. Unlike Extend in the window, it is refused with `extension_not_due` while more time
  is left before the auto-stop than one extension adds: a program that keeps asking keeps the
  runtime running, but never puts its auto-stop more than two extensions away. Right after an
  extension, until `sessions` shows its new `auto_stop_at`, the refusal can come as an operation
  that ends `failed` with the error `extension_not_due` instead of at once.
  `<runtime>` and `--account` name it as for `stop`, and only a runtime with an auto-stop can be
  extended. The preview holds `runtime` (as in `sessions`) and `extend_by`, not the new time: the
  app reads the time left from the runtime as it extends. Once the operation succeeded, its
  `outcome` holds `auto_stop_at`, the new auto-stop, and `auto_stop_on_runtime_at`, when the
  runtime stops itself also with the app closed (`null`: the stop holds only while the app runs).
- **`forward <runtime>`** forwards a port of a runtime on the active account to this computer, as
  the window's "Forward a port" does. `--port` is the port on the runtime (8000 when left out, as
  in the dialog; never 8080, which Colab keeps), `--local-port` the port on this computer (the
  same number when left out), and `--health` a path the app checks through the forward. A runtime
  without a session name, such as one opened in the browser, cannot be forwarded. The preview
  holds `runtime` and `forward` (`session`, `remote_port`, `local_port`, `health_path`, `url`).
  The operation ends once the forward is up (`succeeded`), when it fails first (`failed`, with the
  forward's error, such as `ssh_busy` or `port_in_use`), or when it is closed or its runtime stops
  before that (`cancelled`). After that, `sessions` shows how the forward is doing.
- **`close-forward <local-port>`** closes the forward that listens on that port of this computer,
  or clears one there that failed, as its close button in the window does. Its runtime keeps running and
  billing: the preview holds `forward` (as in `sessions`, with its `url`) and `stops_billing`,
  which is always `false`.
- **`set-auto-stop <runtime>`** gives a runtime on the active account whose auto-stop is off one,
  as the card's "Set auto-stop in …" does: the runtime limit in Settings → Defaults from now, or
  two hours without one. The stop goes on the runtime, so it holds with the app closed, unless
  the runtime cannot start its watchdog again. No option chooses another time. Only a runtime
  this app started can get one (`not_managed` for the others), and only one that has none
  (`has_auto_stop`): an auto-stop that is there is moved by `extend`, which never puts it more
  than two extensions away. Right after an auto-stop was set, before `sessions` shows it, the
  request can be accepted and the operation then end `failed` with the error `has_auto_stop`.
  Cancelling an auto-stop stays in the window, because it loosens a cost guard. `<runtime>` and
  `--account` name it as for `stop`. The preview holds `runtime` (as in `sessions`) and
  `auto_stop_in`. Once the operation succeeded, its `outcome` holds `auto_stop_at` and
  `auto_stop_on_runtime_at`, as an extension's does (`null`: the watchdog could not be started,
  so the stop holds only while the app runs).
- **`exec <runtime>`** runs code on a runtime of the active account: Python, or a Bash script with
  `--bash`, given as `--code <code>` or in the file that `--file` names (`-` reads standard input),
  at most 256 KiB. `<runtime>` and `--account` name it as for `stop`; a runtime without a session
  name the app can reach it by, such as one opened in the browser, cannot run code this way
  (`unnamed_runtime`). The code runs as a program of its own on the runtime, not in the notebook's
  kernel, so it can run for hours: as root, in `/content`, with its standard output and standard
  error together in one file on the runtime. It keeps running until it ends, is cancelled or its
  runtime stops, also when `ctl` is stopped or the app quits; but once the app no longer follows
  it, Colab may end a runtime that nothing is connected to, with the code
  ([COLAB_NOTES.md](COLAB_NOTES.md#when-colab-ends-a-runtime)). What the code starts in the
  background is part of it: the code counts as running until all that it started in its process
  group has ended, with the exit code of the code itself, and a cancel stops that too. To leave a
  program such as a server running after the code, start it in a session of its own (`setsid`).
  Code that runs can change anything on its runtime, even end what stops the runtime on time with
  the app closed; the stops that the app makes itself while it runs still hold. It can read
  anything there too, and its output comes back as it wrote it, with nothing masked: a token it
  prints is in the answer. The idle stop does not count code that runs as activity, only a busy
  GPU: a runtime whose code leaves the GPU unused for longer than the idle stop is stopped with
  the code. The code, and the output the app reads, also go into the Colab CLI's local history of
  the runtime, as with any `colab exec`. The preview holds `runtime` (as in `sessions`), `language`
  (`python` or `bash`), `code_bytes` and `working_dir`.
  The operation has `runtime` (`id`, `label`), `language`, `code_bytes`, `output_file` (the file on
  the runtime with all of the output; `null` until the code runs), `output` (the end of the output
  read so far, at most 64 KiB), `output_skipped_bytes` (how much output comes before that) and
  `exit_code` (`null` while the code runs, and when something ended it). The app reads the output
  every 5 seconds and follows at most 4 runs at once. The operation ends `succeeded` when the code
  exits with 0, and `failed` with the error `code_failed` (with `exit_code` in its `params`) when
  it exits with another code or something on the runtime ends it. It also ends `failed` with the
  error that stopped the app from following it: `session_gone` when the runtime stopped,
  `account_not_active` after a switch to another account, in the window or with `switch-account`,
  or Colab's error after several asks in a row failed. The code may then still run, and
  `output_file` keeps what it writes. `ctl` itself exits 0 whatever the code exits with.
- **`run-plugin <plugin>`** runs a plugin, named by its `id` in `plugins`, as the Plugins page
  does. That page shows the run, and what was entered in its form stays there. `--input
  <id>=<value>` gives one input and can be repeated; an input left out, or given as blank, has its
  default. A secret input is never an argument, which other programs could read and a shell keeps
  in its history: `--secret <id>` names it, and its value is one line of standard input, in the
  order of the flags when there are more. Without `--runtime` the plugin gets a new runtime,
  started on the active account like one from `start`: with the hardware the plugin asks for, or
  `--hardware`, under `--name` or a name made up for it, and with the Defaults and their limits
  for the rest. `--runtime`, with `--account` as for `stop`, runs it on a runtime of the active
  account that this app started. The app runs one plugin at a time (`plugin_running`), and its
  scripts can change anything on the runtime, as code from `exec` can. Google Drive is never
  connected this way, also for a plugin that asks for it: you allow that in the browser, from the
  window. The Hugging Face token saved in the window goes to a plugin that needs it, as in the
  window. The preview holds `plugin` (`id`, `name`), `inputs` (every input with the value the run
  gets, `null` where it has none, without the secret ones), `secrets` (the ids of those given),
  `sends_saved_hf_token` (`null` while it is not known whether one is saved), `runtime` (as in
  `sessions`) or `new_runtime` (as the preview of `start`), the other one being `null`,
  `endpoints`, and `stops_runtime_on_failure`: a runtime started for the plugin is stopped again
  when the plugin fails, and one that was there keeps running.
  The operation has `plugin`, `runtime` (`id`, `label`) or `new_runtime` (`name`, `accelerator`,
  `high_mem`), `progress` (the steps of the new runtime's start, as for `start`), `status` (what
  the plugin last reported: `state`, `stage`, `progress` from 0 to 1, `message` and `outputs`;
  `null` before it has), `log` (the end of its log, at most 64 KiB, with secrets hidden as in the
  window), `log_file` (the file on the runtime with all of it) and `endpoints` (each with `id`,
  `kind`, `label`, `remote_port`, `url` and `forward`). It ends `succeeded` once the plugin is
  ready, and the plugin and its runtime then keep running, and billing, until the runtime stops.
  The app forwards each endpoint to the same port of this computer as the plugin becomes ready,
  or uses the forward to it that is open already, on whichever port; `url` answers once its
  `forward` is `up`, a moment later. `forward` is `null` before that, and when the forward was
  closed or could not be opened (`forward` tries again). It is `null` for good once a later run
  serves that port of the runtime, or a new runtime has its name. The operation ends
  `failed` with `plugin_run_failed` when the plugin reports a failure or ends too early, with
  the error of the start when no runtime could be had, and with `orphan_suspected` when the
  runtime started for the plugin could not be stopped again and may still bill.
- **`upload <runtime>`** and **`download <runtime>`** copy one file between this computer and a
  runtime of the active account. `<runtime>` and `--account` name it as for `exec`. `--file` is the
  file to copy, and `--to` where it goes: the path of the file to write, or a folder that is
  there, where the file keeps its name. Left out, `--to` is `/content` for an upload, and the
  folder `ctl` runs in for a download. A path on this computer is relative to that folder, and one
  on the runtime to `/content`, where `exec` runs code too. On Windows, paths on this computer are
  Windows paths, as anywhere else in the app. A download whose name a file here cannot have, on
  Windows one with a colon, is refused until `--to` names the file to write.
  - **What is there already:** a file at the destination is refused with `file_exists` unless
    `--overwrite` is given, also one that appears there during the copy. It is replaced in one
    step, once the new one has arrived whole, and the new one gets its permissions; until then,
    and after a failure or a cancel, it stays as it was. A folder that is missing is not made.
  - **Folders** are not copied (`not_a_file`). Pack one into an archive first and copy that: for a
    download, `exec` can pack it on the runtime.
  - **Size:** no limit but the free disk space. A file goes in parts, each checked by its SHA-256
    and sent up to 3 times before the copy fails. The runtime's own disk needs room for up to
    128 MiB of parts, and in an upload for the file too, also when it goes to a mounted Google
    Drive. A file that changes while it is copied fails the copy when it is larger than 8 MiB (an
    upload) or 128 MiB (a download).
  - **Which files:** `ctl` runs as you, so it can copy any file on this computer that you can
    read, and write wherever you can. The MCP server is
    [held to one folder](#control-from-an-mcp-client).
  - **Until it is done:** the copy goes on when `ctl` is stopped, and fails when the runtime stops,
    the account is switched (`account_not_active`) or the app quits before all of the file has
    arrived. After the last two, the parts it had on the runtime stay in its `/tmp` until the
    runtime ends. An upload to a mounted Google Drive whose runtime ends in the last step can
    leave a hidden `.colab-playground-file-….part` there. If the connection is lost for good or
    the account is switched in that step, the operation ends `failed` and its error says that the
    file may be in its place all the same.
  - **Account changes** do not wait for a copy: they stop what it is sending at that moment. The
    copy waits until the change is done, also while the user signs in to another account, and
    goes on if its own is still the active one.

  The preview holds `runtime` (as in `sessions`), `local_path`, `remote_path` (for an upload to a
  folder, that folder), `bytes` (`null` for a download), `replaces_file` (whether a file is at the
  destination; `null` for an upload) and `overwrite`: the app does not look at the runtime before
  the copy starts. The operation has `runtime` (`id`, `label`), `local_path`, `remote_path`,
  `bytes` (`null` until a download knows it), `transferred_bytes` and, once it succeeded,
  `sha256`, that of the whole file.
- **`refresh`** fetches the usage of every saved account and lists their runtimes again, as the
  window's refresh does. While the app manages runtimes, the cost-guard round that comes with it
  stops any of them that crossed one of its limits, as the rounds the app runs on its own do;
  that is why it needs changes allowed. The preview holds `accounts` (`id`, `email`), whose
  usage is fetched and whose runtimes are listed, `guard_round`, whether a round comes with it,
  and `guarded`, the runtimes the round checks (as in `sessions`; `null` while the runtimes are
  not listed, or an account's could not be). The operation ends once the usage is back and the
  runtimes have been listed again after it, so `usage` and `sessions` then show what it found; a
  runtime the round stopped is in `ended` with the reason `guard`. It also succeeds when an
  account could not be read: that account is marked in `usage` and `sessions` as the window
  marks it. It fails only when the usage or the runtimes could not be fetched at all, or when
  the runtimes could not be listed again because the CLI or the last saved account went away
  meanwhile.
- **`switch-account <account>`** makes a saved account the active one, as the window's switch
  does. `<account>` is an email, in any case, or an account id, as `accounts` lists them. The
  preview holds what the switch dialog lists: `from` (`null` when no saved account is active) and
  `to`, each with `id` and `email`; `forwards_closing`, the forwards the switch closes (as in
  `sessions`, with their `url`); and `runtimes_left_running`, the runtimes on the account
  switched from, as in `sessions` (`null` when that account's runtimes are not known). Those keep
  running and billing until their auto-stop, or, where there is none, until they are stopped. An
  auto-stop whose `auto_stop_on_runtime_at` is `null` holds only while the app runs, whichever
  account is active. Code that `exec` runs there keeps running too, but the app stops following
  it: its operation ends `failed` with `account_not_active`, as does that of a file being copied.
  Colab may end any of those runtimes that nothing is connected to, with the work on it
  ([COLAB_NOTES.md](COLAB_NOTES.md#when-colab-ends-a-runtime)). Signing in and removing an account
  stay in the window.
- **Operations.** Every change answers `--yes` at once with `{"operation": {…}}`, as
  `ctl operation <id>` shows it: each waits on Colab or on a forward's connection, which takes
  seconds or longer, and the app answers one request at a time. An operation has `id`, `kind`
  (`start`, `stop`, `extend`, `forward`, `close_forward`, `set_auto_stop`, `exec`, `run_plugin`,
  `upload`, `download`, `refresh` or `switch_account`), `state` (`running`, `succeeded`, `failed`
  with an `error`, or `cancelled`),
  `cancelling`, `started_at`, `ended_at` and `account` (`id`, `email`: the account it acts on, the
  one switched to for a switch, and `null` for a refresh, which covers every saved account). By
  kind, it has `runtime` (for a start `name`, `accelerator`, `high_mem`; for a stop, an
  extension, a set auto-stop or code `id`, `label`) or `forward` (as in the preview of
  `forward`); an extension also has `extend_by` and `outcome`, a set auto-stop `auto_stop_in` and
  `outcome`, and code, a plugin and a file what `exec`, `run-plugin` and `upload` list. A refresh
  has `guard_round`, and a switch `from` (`id`, `email`; `null` when no saved account was
  active). A start also has `progress`, its steps as
  the window lists them (each with an `event` such as `allocating`, `waiting_for_capacity`,
  `probed`, `releasing`, `retrying` or `ready`; a wait for a free machine is one
  `waiting_for_capacity` step, its latest), and once it succeeded `outcome` (`name`,
  `hardware`, `attempts`, `below_spec`, `watchdog`, `started_at`). `ok` only says that the app
  answered; how the operation went is its `state`.
- **Waiting:** `operation <id> --wait <seconds>` asks again until the operation ends or the time
  is up, then answers as `operation <id>` does. A wait that runs out answers with the operation
  still `running`: that is not a failure, and the operation goes on.
- **Cancelling:** `cancel <id> --yes` asks a start to stop and to give back anything it got; it
  answers at once, with the operation still `running` and `cancelling`. The operation ends as
  `cancelled` once nothing it got is left billing. If a runtime could not be given back, it ends
  as `failed` with the error `orphan_suspected` instead, and that runtime may still bill:
  `sessions` lists it, unless its account is among `unlisted_accounts`, and `stop` ends it. Cancel
  in the window ends the operation the same way. For code that runs, `cancel <id> --yes` stops
  the code and what it started in its process group (asked to end, then killed after 5 seconds;
  a program that left the group, as a daemon does, keeps running), and the operation ends as
  `cancelled` with what the code wrote last in `output`. For a plugin, `cancel <id> --yes` does
  what Cancel on the Plugins page does: it stops the plugin's script, and a runtime started for it
  as well, while one that was there keeps running. A runtime that could not be stopped ends this
  operation as `failed` with `orphan_suspected` too. For a file, `cancel <id> --yes` stops the copy
  and removes what had arrived; one whose file is being put in its place by then still ends
  `succeeded`.
  Only a start, code that runs, a plugin's run or a file's copy can be cancelled
  (`not_cancellable` for the others: a forward that is still coming up ends when `close-forward`
  closes it), and not once it
  has ended (`operation_ended`): a plugin that is ready ends with its runtime (`stop`). Nothing else cancels: a `ctl` that is stopped or killed while it waits
  leaves the operation running.
- **How long an id lasts:** until the app quits, and the app keeps the 100 operations that ended
  last. For an id from before that, from before a restart, or one it never gave, `operation`
  answers `unknown_operation`, which says nothing about how the operation went: `sessions` shows
  what runs.

## Control from an MCP client

`colab-playground mcp` offers the commands of `ctl` as the tools of a
[Model Context Protocol](https://modelcontextprotocol.io) server, for agents and editors that speak
MCP. Each tool call is one `ctl` request: it asks the running app, under the same two switches in
Settings → Command line, and the window shows what it does. Like `ctl`, it never starts the app,
signs in or runs `colab`.

Add it to the client as a server it starts itself (the stdio transport): the command is the path
"Program to run" shows in Settings, and the argument is `mcp`. In a client set up with a JSON
file, that is:

```json
{
  "mcpServers": {
    "colab-playground": {
      "command": "/path/from/program-to-run/colab-playground",
      "args": ["mcp"]
    }
  }
}
```

The backend is chosen as for `ctl`: add `"--mock"` to `args` (and
`"env": {"COLAB_PLAYGROUND_CONFIG_DIR": "…"}` when the app uses one) to reach a copy that shows
demo data. `mcp --help` prints the usage.

**Which files it may copy:** none, until you name a folder. Add `"--files", "/path/to/a/folder"` to
`args`, and `upload_file` and `download_file` read and write files in that folder and the folders
in it, and nowhere else on this computer (`file_not_allowed`): a path that leads out of it with
`..` or through a link is refused too. What an agent reads can talk it into copying a file you
never meant to share, so give it a folder with nothing private in it.

| Tool | Does what | Arguments |
| --- | --- | --- |
| `get_status` | `ctl status` | |
| `list_accounts` | `ctl accounts` | |
| `list_runtimes` | `ctl sessions` | |
| `get_usage` | `ctl usage` | |
| `list_plugins` | `ctl plugins` | |
| `start_runtime` | `ctl start` | `hardware`, `name`, `yes` |
| `stop_runtime` | `ctl stop` | `runtime`, `account`, `yes` |
| `extend_auto_stop` | `ctl extend` | `runtime`, `account`, `yes` |
| `forward_port` | `ctl forward` | `runtime`, `port`, `local_port`, `health`, `account`, `yes` |
| `close_forward` | `ctl close-forward` | `local_port`, `yes` |
| `set_auto_stop` | `ctl set-auto-stop` | `runtime`, `account`, `yes` |
| `refresh` | `ctl refresh` | `yes` |
| `switch_account` | `ctl switch-account` | `account`, `yes` |
| `get_operation` | `ctl operation` | `id`, `wait` |
| `cancel_operation` | `ctl cancel` | `id`, `yes` |
| `run_code` | `ctl exec` | `runtime`, `code`, `language` (`python` or `bash`), `account`, `yes` |
| `run_plugin` | `ctl run-plugin` | `plugin`, `inputs`, `runtime`, `account`, `hardware`, `name`, `yes` |
| `upload_file` | `ctl upload` | `runtime`, `file`, `to`, `overwrite`, `account`, `yes` |
| `download_file` | `ctl download` | `runtime`, `file`, `to`, `overwrite`, `account`, `yes` |

- **Arguments:** a tool takes the arguments of its `ctl` command under the same names, with `_` for
  `-` (`local_port` for `--local-port`), and checks them as `ctl` does, but for a shorter `wait`
  (see **Waiting**); the description of each argument says which values it takes and what the app
  uses when it is left out. A path on this computer is relative to the folder of `--files`, which is
  also where a download goes without `to`. Two tools take their arguments another way. `run_code`
  takes the code itself in `code`, at most 256 KiB, where `ctl exec` takes `--code` or `--file`, and
  `language` where `ctl exec` takes `--bash`. `run_plugin` takes all inputs as one object in
  `inputs`, by id, and no secret ones: what an agent passes to a tool stays in its conversation. A
  plugin runs without a secret that is optional; one that requires it is run in the window or with
  `ctl run-plugin --secret`.
- **Answers:** what `ctl` would print, as the call's text and as its structured content. The call
  is an error (`isError`) when `ok` is `false`, with the codes in the table above; arguments the
  tool cannot take answer `invalid_arguments` that way too.
- **Changes:** a tool that takes `yes` answers with a preview unless `yes` is `true`, as `ctl` does
  without `--yes`. The tools say which of them only read, which add something (start, extend,
  forward, set an auto-stop) and which can end or delete something (stop, close a forward, cancel,
  refresh with its cost-guard round, switch accounts with the forwards it closes, run code or a
  plugin, copy a file, which can replace one), so a client that asks before a call can tell them
  apart.
- **Waiting:** `get_operation` waits at most 30 seconds in one call, because clients commonly
  give up on a call after a minute. Calling it again waits more; the operation goes on either way.
- **Cancelling:** calls are answered one at a time, in the order they came. A call that the client
  cancels before its turn is left undone. One that has reached the app goes on, as a `ctl`
  request does, and an operation it began ends on its own or with `cancel_operation`.
- **Protocol versions:** 2024-11-05 to 2025-11-25, and 2026-07-28. The server offers tools only.

### Compared with Google's `colab-mcp`

Google's [colab-mcp](https://github.com/googlecolab/colab-mcp) (as of December 2026) connects an
agent to a notebook that is open in your browser. The two do different things and can be used side
by side:

| | `colab-playground mcp` | `colab-mcp` |
| --- | --- | --- |
| Works on | The runtimes the app lists on your saved accounts, with no browser open | The notebook in the browser tab it opened |
| Tools | The ones above, always the same | One of its own, `open_colab_browser_connection`. The notebook page adds the others, for working on its cells, once it is connected, so the client must notice a tool list that changes (`notifications/tools/list_changed`) |
| Running code | `run_code` runs a program of its own on the runtime. It shares no variables with a notebook or with the call before it, can run for hours, and is followed by its operation to an exit code | Code goes into cells of the notebook and runs in its kernel, so variables stay from one cell to the next, and the results stay in the notebook |
| Runtimes and costs | Starts, stops and extends runtimes within the limits you set, and answers with a preview before each change | Uses the runtime the notebook is connected to |
| Files | `upload_file` and `download_file` | No tool of its own |

Take `colab-mcp` to work on a notebook together with an agent, and this server to have an agent
manage runtimes and run jobs on them.
