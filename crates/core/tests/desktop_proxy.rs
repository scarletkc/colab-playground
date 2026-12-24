//! The proxy from GNOME's settings, read through a fake `gsettings`.
#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use colab_playground_core::host::{Host, ScriptRequest};
use colab_playground_core::{CancelToken, http};

const SETTINGS_FILE: &str = "CPG_TEST_PROXY_SETTINGS";
const SHOW: &str =
    r#"printf '%s|%s|%s\n' "${http_proxy-unset}" "${https_proxy-unset}" "${no_proxy-unset}""#;

fn settings(mode: &str, port: u16) -> String {
    format!(
        "org.gnome.system.proxy ignore-hosts ['localhost']\n\
         org.gnome.system.proxy mode '{mode}'\n\
         org.gnome.system.proxy.http host '127.0.0.1'\n\
         org.gnome.system.proxy.http port {port}\n"
    )
}

fn run(req: ScriptRequest) -> String {
    let out = Host::Local.run_quiet(req, &CancelToken::new()).unwrap();
    assert!(out.success(), "{out:?}");
    out.stdout
}

/// Runs the test `name` of this file again as an app that GNOME started: a home and a `PATH` of
/// its own and, but for `extra`, no proxy variables.
fn as_desktop_app(name: &str, port: u16, extra: &str) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings");
    std::fs::write(&file, settings("manual", port)).unwrap();
    let gsettings = dir.path().join("gsettings");
    std::fs::write(&gsettings, format!("#!/bin/sh\ncat \"${SETTINGS_FILE}\"\n")).unwrap();
    std::fs::set_permissions(&gsettings, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = format!(
        "unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY
        export HOME=\"$1\" PATH=\"$1:$PATH\" {SETTINGS_FILE}=\"$2\" XDG_CURRENT_DESKTOP=ubuntu:GNOME
        {extra}
        exec \"$3\" --exact \"$4\" --nocapture 2>&1"
    );
    let req = ScriptRequest::new(script)
        .arg(dir.path().to_string_lossy())
        .arg(file.to_string_lossy())
        .arg(std::env::current_exe().unwrap().to_string_lossy())
        .arg(name);
    let out = Host::Local.run_quiet(req, &CancelToken::new()).unwrap();
    assert!(out.success(), "{}", out.stdout);
    assert!(out.stdout.contains("1 passed"), "{}", out.stdout);
}

#[test]
fn commands_follow_the_desktop_proxy() {
    let Some(file) = std::env::var_os(SETTINGS_FILE) else {
        return as_desktop_app("commands_follow_the_desktop_proxy", 7890, "");
    };
    let proxy = "http://127.0.0.1:7890";
    let expected = format!("{proxy}|{proxy}|localhost,.localhost");
    assert_eq!(run(ScriptRequest::new(SHOW)), expected);
    assert_eq!(run(ScriptRequest::new(SHOW).login_shell()), expected);
    let git = Host::Local
        .run_program(
            "sh",
            &["-c".into(), SHOW.into()],
            &[],
            &CancelToken::new(),
            None,
        )
        .unwrap();
    assert_eq!(git.stdout, expected);
    // What a caller sets itself wins.
    assert_eq!(
        run(ScriptRequest::new(SHOW).env("https_proxy", "http://own:1")),
        format!("{proxy}|http://own:1|localhost,.localhost")
    );
    // A proxy program that is turned off or moved while the app runs.
    std::fs::write(Path::new(&file), settings("none", 7890)).unwrap();
    assert_eq!(run(ScriptRequest::new(SHOW)), "unset|unset|unset");
    std::fs::write(Path::new(&file), settings("manual", 8118)).unwrap();
    assert!(run(ScriptRequest::new(SHOW)).starts_with("http://127.0.0.1:8118|"));
}

#[test]
fn a_proxy_in_the_environment_wins() {
    if std::env::var_os(SETTINGS_FILE).is_none() {
        let name = "a_proxy_in_the_environment_wins";
        as_desktop_app(name, 7890, "export HTTPS_PROXY=http://own:1");
        // Set to nothing, which turns the desktop's proxy off for this app.
        as_desktop_app(name, 7890, "export HTTPS_PROXY=");
        return as_desktop_app(
            name,
            7890,
            "printf 'export HTTPS_PROXY=http://own:1' >\"$HOME/.bash_profile\"",
        );
    }
    assert_eq!(run(ScriptRequest::new(SHOW)), "unset|unset|unset");
    assert_eq!(
        run(ScriptRequest::new(SHOW).login_shell()),
        "unset|unset|unset"
    );
}

#[test]
fn hosts_that_the_environment_exempts_stay_exempt() {
    if std::env::var_os(SETTINGS_FILE).is_none() {
        return as_desktop_app(
            "hosts_that_the_environment_exempts_stay_exempt",
            7890,
            "export NO_PROXY=.corp,10.0.0.1",
        );
    }
    assert!(run(ScriptRequest::new(SHOW)).ends_with("|.corp,10.0.0.1"));
}

#[test]
fn other_desktops_are_left_alone() {
    if std::env::var_os(SETTINGS_FILE).is_none() {
        return as_desktop_app(
            "other_desktops_are_left_alone",
            7890,
            "export XDG_CURRENT_DESKTOP=KDE",
        );
    }
    assert_eq!(run(ScriptRequest::new(SHOW)), "unset|unset|unset");
}

#[test]
fn the_apps_own_requests_use_the_desktop_proxy() {
    let name = "the_apps_own_requests_use_the_desktop_proxy";
    if std::env::var_os(SETTINGS_FILE).is_some() {
        // `.invalid` never resolves, so only a proxy can answer.
        let answer = http::default_client()
            .get("http://colab.invalid/", &[])
            .unwrap();
        assert_eq!(answer.status, 204);
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut stream = BufReader::new(stream);
        // The tunnel to the host, then the request inside it.
        for (start, answer) in [
            ("CONNECT colab.invalid:80 ", "200 OK"),
            ("GET / ", "204 No Content"),
        ] {
            let lines: Vec<String> = (&mut stream)
                .lines()
                .map(|line| line.unwrap())
                .take_while(|line| !line.is_empty())
                .collect();
            assert!(lines[0].starts_with(start), "{lines:?}");
            write!(stream.get_mut(), "HTTP/1.1 {answer}\r\n\r\n").unwrap();
        }
    });
    as_desktop_app(name, port, "");
}
