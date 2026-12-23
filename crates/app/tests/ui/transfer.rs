//! `ctl upload` and `ctl download`: one file copied between this computer and a runtime.
//!
//! The mock's runtimes keep their files in memory, and the files here are real ones in a folder
//! of the test's own. A copy runs to its end at the next settle, so it is seen running by asking
//! before settling.

use std::{ffi::OsStr, fs, path::Path, thread, time::Duration};

use colab_playground::{
    control::{self, Code, Command, TransferArgs},
    i18n::{self, keys},
    state::TRANSFER_LIMIT,
};
use colab_playground_core::mock::{MOCK_SAMPLE_FILE, MockFailures, MockScenario};
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::{
    control::{ALLOWED, CHANGES_ALLOWED, ask, cancel, data, followed, operation, refusal, serving},
    support::{ConfigDir, Options, TestApp},
};

/// The demo: its active account has the named runtimes `a100-7f3a` and `t4-91c2`.
fn demo(settings: &str, failures: MockFailures) -> Options {
    Options {
        config: ConfigDir::TempWith(settings.into()),
        failures,
        ..Options::scenario(MockScenario::demo())
    }
}

fn args(file: &str, to: Option<&str>, yes: bool) -> TransferArgs {
    TransferArgs {
        runtime: "t4-91c2".into(),
        account: None,
        file: file.into(),
        to: to.map(str::to_owned),
        overwrite: false,
        yes,
    }
}

fn upload(file: &Path, to: Option<&str>, yes: bool) -> Command {
    Command::Upload(args(&file.to_string_lossy(), to, yes))
}

fn download(file: &str, to: &Path, yes: bool) -> Command {
    Command::Download(args(file, Some(&to.to_string_lossy()), yes))
}

/// `command`, told to replace what is there.
fn replacing(command: Command) -> Command {
    let over = |args| TransferArgs {
        overwrite: true,
        ..args
    };
    match command {
        Command::Upload(args) => Command::Upload(over(args)),
        Command::Download(args) => Command::Download(over(args)),
        other => other,
    }
}

fn now(app: &mut TestApp<'_>, id: &str) -> Value {
    followed(ask(app, operation(id))).0
}

/// Copies to the end and returns the operation as it ended.
fn copy(app: &mut TestApp<'_>, command: Command) -> Value {
    let (_, id) = followed(ask(app, command));
    app.settle();
    now(app, &id)
}

fn activity(app: &mut TestApp<'_>) -> Value {
    data(ask(app, Command::Status))["activity"].clone()
}

fn toast(app: &mut TestApp<'_>, key: &str, file: &str) -> gpui::SharedString {
    app.cx
        .update(|_, cx| i18n::tr_args(cx, key, &[("file", file), ("name", "t4-91c2")]))
}

#[gpui::test]
fn a_file_goes_to_a_runtime_and_comes_back(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, MockFailures::default()));
    let dir = tempfile::tempdir().expect("a temp dir");
    let file = dir.path().join("in.csv");
    fs::write(&file, "a,b\n").expect("a file");

    let preview = data(ask(&mut app, upload(&file, None, false)));
    let preview = &preview["preview"];
    assert_eq!(preview["runtime"]["label"], "t4-91c2");
    assert_eq!(preview["local_path"], json!(file));
    assert_eq!(preview["remote_path"], "/content");
    assert_eq!(preview["bytes"], 4);
    assert_eq!(preview["replaces_file"], Value::Null, "not looked at yet");
    app.settle();
    assert!(app.toasts().is_empty(), "a preview copies nothing");

    let (running, id) = followed(ask(&mut app, upload(&file, None, true)));
    assert_eq!(running["kind"], "upload");
    assert_eq!(running["state"], "running");
    assert_eq!(running["cancelling"], false);
    assert_eq!(running["account"]["email"], "ada@example.com");
    assert_eq!(running["bytes"], 4);
    assert_eq!(running["transferred_bytes"], 0);
    assert_eq!(running["sha256"], Value::Null);
    let notice = toast(&mut app, keys::CTL_UPLOADING_TOAST, "in.csv");
    assert!(app.toasts().contains(&notice));
    assert_eq!(activity(&mut app), json!(["copying_files"]));
    app.settle();
    let ended = now(&mut app, &id);
    assert_eq!(ended["state"], "succeeded", "{ended}");
    assert_eq!(ended["remote_path"], "/content/in.csv", "under its name");
    assert_eq!(ended["transferred_bytes"], 4);
    assert!(ended["sha256"].as_str().is_some_and(|hex| hex.len() == 64));
    assert_eq!(activity(&mut app), json!([]));

    // Into a folder that is there, under the name it has on the runtime.
    let back = dir.path().join("back");
    fs::create_dir(&back).expect("a folder");
    let preview = data(ask(&mut app, download("in.csv", &back, false)));
    let preview = &preview["preview"];
    assert_eq!(preview["remote_path"], "/content/in.csv");
    assert_eq!(preview["local_path"], json!(back.join("in.csv")));
    assert_eq!(preview["bytes"], Value::Null, "not looked at yet");
    assert_eq!(preview["replaces_file"], false);
    let (running, id) = followed(ask(&mut app, download("in.csv", &back, true)));
    assert_eq!(running["kind"], "download");
    assert_eq!(running["bytes"], Value::Null);
    let notice = toast(&mut app, keys::CTL_DOWNLOADING_TOAST, "in.csv");
    assert!(app.toasts().contains(&notice));
    app.settle();
    let downloaded = now(&mut app, &id);
    assert_eq!(downloaded["state"], "succeeded", "{downloaded}");
    assert_eq!(downloaded["bytes"], 4);
    assert_eq!(downloaded["sha256"], ended["sha256"]);
    assert_eq!(
        fs::read_to_string(back.join("in.csv")).expect("the copy"),
        "a,b\n"
    );

    let other = copy(
        &mut app,
        upload(&file, Some("./sample_data/../b.csv"), true),
    );
    assert_eq!(other["remote_path"], "/content/b.csv", "{other}");
    assert_eq!(
        refusal(ask(&mut app, cancel(&id, true))),
        Code::OperationEnded
    );
}

#[gpui::test]
fn a_file_that_is_there_is_replaced_only_when_asked(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, MockFailures::default()));
    let dir = tempfile::tempdir().expect("a temp dir");
    let file = dir.path().join("README.md");
    fs::write(&file, "mine").expect("a file");
    let (sample, text) = MOCK_SAMPLE_FILE;

    // On this computer the preview says so already.
    for yes in [false, true] {
        assert_eq!(
            refusal(ask(&mut app, download(sample, dir.path(), yes))),
            Code::FileExists
        );
    }
    let preview = data(ask(
        &mut app,
        replacing(download(sample, dir.path(), false)),
    ));
    assert_eq!(preview["preview"]["replaces_file"], true);
    // On the runtime it shows once the copy runs.
    let refused = copy(&mut app, upload(&file, Some(sample), true));
    assert_eq!(refused["state"], "failed");
    assert_eq!(refused["error"]["kind"], "file_exists");
    assert_eq!(refused["error"]["params"]["path"], sample);

    let replaced = copy(&mut app, replacing(download(sample, dir.path(), true)));
    assert_eq!(replaced["state"], "succeeded", "{replaced}");
    assert_eq!(fs::read_to_string(&file).expect("the copy"), text);
    fs::write(&file, "mine").expect("a file");
    let replaced = copy(&mut app, replacing(upload(&file, Some(sample), true)));
    assert_eq!(replaced["state"], "succeeded", "{replaced}");
    assert_eq!(replaced["bytes"], 4);
}

#[gpui::test]
fn what_cannot_be_copied_is_refused(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, MockFailures::default()));
    let dir = tempfile::tempdir().expect("a temp dir");
    let file = dir.path().join("in.csv");
    fs::write(&file, "a").expect("a file");
    for yes in [false, true] {
        for (command, code) in [
            (
                upload(&dir.path().join("none"), None, yes),
                Code::FileNotFound,
            ),
            (upload(dir.path(), None, yes), Code::NotAFile),
            (
                download("a.csv", &dir.path().join("no/a.csv"), yes),
                Code::FileNotFound,
            ),
            // The app runs in another folder than whoever asks.
            (upload(Path::new("in.csv"), None, yes), Code::InvalidRequest),
            (
                Command::Download(args("a.csv", None, yes)),
                Code::InvalidRequest,
            ),
        ] {
            assert_eq!(refusal(ask(&mut app, command.clone())), code, "{command:?}");
        }
        let Command::Upload(elsewhere) = upload(&file, None, yes) else {
            panic!("an upload");
        };
        let elsewhere = Command::Upload(TransferArgs {
            runtime: "cpu-0b5e".into(),
            ..elsewhere
        });
        assert_eq!(refusal(ask(&mut app, elsewhere)), Code::AccountNotActive);
    }
    let named_as_folder = dir.path().join("sample_data");
    fs::write(&named_as_folder, "a").expect("a file");
    let folder = copy(&mut app, replacing(upload(&named_as_folder, None, true)));
    assert_eq!(folder["error"]["kind"], "not_a_file", "{folder}");
    fs::remove_file(&named_as_folder).expect("removed");
    let missing = copy(&mut app, download("none.csv", dir.path(), true));
    assert_eq!(missing["state"], "failed");
    assert_eq!(missing["error"]["kind"], "file_not_found");
    assert_eq!(missing["error"]["params"]["path"], "/content/none.csv");
    assert!(!dir.path().join("none.csv").exists());
    assert_eq!(
        fs::read_dir(dir.path()).expect("the folder").count(),
        1,
        "a copy that failed leaves nothing"
    );
}

#[gpui::test]
fn a_copy_is_cancelled_and_leaves_nothing(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, MockFailures::default()));
    let dir = tempfile::tempdir().expect("a temp dir");
    let (sample, _) = MOCK_SAMPLE_FILE;
    let (_, id) = followed(ask(&mut app, download(sample, dir.path(), true)));
    let preview = data(ask(&mut app, cancel(&id, false)));
    assert_eq!(preview["preview"]["operation"]["state"], "running");
    assert_eq!(now(&mut app, &id)["cancelling"], false, "only a preview");
    let (cancelling, _) = followed(ask(&mut app, cancel(&id, true)));
    assert_eq!(cancelling["cancelling"], true);
    let notice = toast(&mut app, keys::CTL_CANCELLING_TRANSFER_TOAST, "README.md");
    assert!(app.toasts().contains(&notice));
    app.settle();
    let ended = now(&mut app, &id);
    assert_eq!(ended["state"], "cancelled", "{ended}");
    assert_eq!(ended["error"], Value::Null);
    assert_eq!(fs::read_dir(dir.path()).expect("the folder").count(), 0);
}

#[gpui::test]
fn only_so_many_files_are_copied_at_once(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, MockFailures::default()));
    let dir = tempfile::tempdir().expect("a temp dir");
    let (sample, _) = MOCK_SAMPLE_FILE;
    let to = |at: usize| dir.path().join(format!("copy-{at}"));
    for at in 0..TRANSFER_LIMIT {
        followed(ask(&mut app, download(sample, &to(at), true)));
    }
    assert_eq!(
        refusal(ask(&mut app, download(sample, &to(TRANSFER_LIMIT), true))),
        Code::TransferLimitReached
    );
    app.settle();
    let copied = copy(&mut app, download(sample, &to(TRANSFER_LIMIT), true));
    assert_eq!(copied["state"], "succeeded", "{copied}");
}

#[gpui::test]
fn a_copy_that_fails_says_why(cx: &mut TestAppContext) {
    let failures = MockFailures {
        transfer_fails: true,
        ..MockFailures::default()
    };
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, failures));
    let dir = tempfile::tempdir().expect("a temp dir");
    let (sample, _) = MOCK_SAMPLE_FILE;
    let failed = copy(&mut app, download(sample, dir.path(), true));
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"]["kind"], "transfer_failed");
}

#[gpui::test]
fn ctl_is_told_what_is_at_the_paths_it_names(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(CHANGES_ALLOWED, MockFailures::default()));
    // The request, and the look at the file, come from threads of their own.
    app.cx.executor().allow_parking();
    let (owned, _owner) = serving(&mut app);
    let dir = tempfile::tempdir().expect("a temp dir");
    let file = dir.path().join("in.csv");
    fs::write(&file, "a,b").expect("writes");
    for (file, answered) in [
        (file, "/data/preview/bytes"),
        (dir.path().join("none.csv"), "/error/message"),
    ] {
        let state = owned.path().as_os_str().to_owned();
        let asked = thread::spawn(move || {
            let args = ["upload", "t4-91c2", "--file"].map(OsStr::new);
            let args = [&args[..], &[file.as_os_str()]].concat();
            control::run_ctl(&args, Some("mock"), Some(state)).stdout
        });
        while !asked.is_finished() {
            app.settle();
            thread::sleep(Duration::from_millis(5));
        }
        let answer = asked.join().expect("ctl ran");
        let answer: Value = serde_json::from_str(&answer).expect("JSON");
        assert!(
            answer.pointer(answered).is_some_and(|it| !it.is_null()),
            "{answer}"
        );
    }
}

#[gpui::test]
fn copying_files_needs_the_permission_to_change_things(cx: &mut TestAppContext) {
    let mut app = TestApp::with(cx, demo(ALLOWED, MockFailures::default()));
    let dir = tempfile::tempdir().expect("a temp dir");
    let (sample, _) = MOCK_SAMPLE_FILE;
    for yes in [false, true] {
        for command in [
            download(sample, dir.path(), yes),
            upload(&dir.path().join("in.csv"), None, yes),
        ] {
            assert_eq!(refusal(ask(&mut app, command)), Code::ChangesOff);
        }
    }
}
