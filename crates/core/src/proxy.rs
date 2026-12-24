//! The proxy set in GNOME's settings. GNOME puts it in no environment variable, and the
//! variables are all that the programs this crate starts, and its own HTTP client, look at.

use std::net::IpAddr;
use std::time::Duration;

use crate::clock::CancelToken;
use crate::host::{Platform, login_env_var, run_local_program};
use crate::http::encode_query;

/// Whatever one of these holds is the user's own choice, even nothing at all.
const PROXY_VARS: [&str; 6] = [
    "http_proxy",
    "HTTP_PROXY",
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
];
const NO_PROXY_VARS: [&str; 2] = ["no_proxy", "NO_PROXY"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Server {
    host: String,
    port: u16,
    /// User name and password.
    login: Option<(String, String)>,
}

impl Server {
    fn url(&self) -> String {
        let login = match &self.login {
            Some((user, password)) => {
                format!("{}:{}@", encode_query(user), encode_query(password))
            }
            None => String::new(),
        };
        format!("http://{login}{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DesktopProxy {
    http: Option<Server>,
    https: Option<Server>,
    /// Hosts reached without the proxy, as `no_proxy` lists them.
    bypass: Vec<String>,
}

/// The proxy to use because the user's environment names none. Read anew each time: the app
/// stays open in the tray while proxy programs turn this setting on and off.
pub(crate) fn desktop_proxy() -> Option<DesktopProxy> {
    if Platform::current() != Some(Platform::Linux) {
        return None;
    }
    // GLib's own test for a desktop that keeps its proxy in these settings; elsewhere they can
    // hold a value that nothing uses.
    if !std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|names| names.contains("GNOME")) {
        return None;
    }
    let out = run_local_program(
        "gsettings",
        &["list-recursively".into(), "org.gnome.system.proxy".into()],
        Vec::new(),
        &CancelToken::new(),
        Some(Duration::from_secs(2)),
    )
    .ok()
    .filter(|out| out.success())?;
    let mut proxy = parse(&out.stdout)?;
    if login_env_var(&PROXY_VARS).is_some() {
        return None;
    }
    if let Some(own) = login_env_var(&NO_PROXY_VARS) {
        proxy.bypass = own.split(',').map(|host| host.trim().to_owned()).collect();
    }
    Some(proxy)
}

impl DesktopProxy {
    /// In lower case, which every program reads; curl, and so git, ignores `HTTP_PROXY`.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        for (key, server) in [("http_proxy", &self.http), ("https_proxy", &self.https)] {
            if let Some(server) = server {
                env.push((key.to_owned(), server.url()));
            }
        }
        env.push(("no_proxy".to_owned(), self.bypass.join(",")));
        env
    }

    #[cfg(feature = "http")]
    pub(crate) fn for_url(&self, url: &str) -> Option<ureq::Proxy> {
        let server = if url.starts_with("http://") {
            self.http.as_ref()
        } else {
            self.https.as_ref()
        }?;
        let mut proxy = ureq::Proxy::builder(ureq::ProxyProtocol::Http)
            .host(&server.host)
            .port(server.port);
        if let Some((user, password)) = &server.login {
            proxy = proxy.username(user).password(password);
        }
        for host in &self.bypass {
            proxy = proxy.no_proxy(host);
        }
        proxy.build().ok()
    }
}

/// Reads what `gsettings list-recursively org.gnome.system.proxy` prints. `None` unless a
/// manual HTTP or HTTPS proxy is set: these variables cannot say what an automatic
/// configuration script says, and the Colab CLI is installed without support for SOCKS.
fn parse(settings: &str) -> Option<DesktopProxy> {
    let get = |schema: &str, key: &str| {
        settings.lines().find_map(|line| {
            let mut parts = line.splitn(3, ' ');
            (parts.next() == Some(schema) && parts.next() == Some(key))
                .then(|| parts.next())
                .flatten()
        })
    };
    let text = |schema: &str, key: &str| {
        get(schema, key)
            .and_then(|value| strings(value).into_iter().next())
            .unwrap_or_default()
    };
    if text("org.gnome.system.proxy", "mode") != "manual" {
        return None;
    }
    let server = |schema: &str| {
        let host = text(schema, "host");
        let port = get(schema, "port")?
            .parse()
            .ok()
            .filter(|port| *port != 0)?;
        is_host(&host).then_some(Server {
            host,
            port,
            login: None,
        })
    };
    const HTTP: &str = "org.gnome.system.proxy.http";
    let mut http = server(HTTP);
    if let Some(http) = &mut http
        && get(HTTP, "use-authentication") == Some("true")
    {
        http.login = Some((
            text(HTTP, "authentication-user"),
            text(HTTP, "authentication-password"),
        ));
    }
    // As GNOME does, HTTPS goes through the HTTP proxy when it has none of its own.
    let https = server("org.gnome.system.proxy.https").or_else(|| http.clone());
    // Missing only when `http` is too.
    https.as_ref()?;
    let bypass = get("org.gnome.system.proxy", "ignore-hosts")
        .map(strings)
        .unwrap_or_default()
        .iter()
        .flat_map(|entry| bypass_entries(entry))
        .collect();
    Some(DesktopProxy {
        http,
        https,
        bypass,
    })
}

/// Whether `host` can stand in a URL as it is. The setting is free text, and a whole URL is an
/// easy mistake there; GNOME ignores such a value as well.
fn is_host(host: &str) -> bool {
    let name = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'));
    match name {
        Some(address) => address.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        }
    }
}

/// To GNOME, `example.com`, `.example.com` and `*.example.com` all mean the domain and every
/// name under it. Programs differ on what each of them means in `no_proxy`, but agree on the
/// first two together.
fn bypass_entries(entry: &str) -> Vec<String> {
    let name = entry.trim().trim_start_matches('*').trim_start_matches('.');
    let address = name.split('/').next().unwrap_or_default();
    if name.is_empty() {
        Vec::new()
    } else if address.parse::<IpAddr>().is_ok() {
        vec![name.to_owned()]
    } else {
        vec![name.to_owned(), format!(".{name}")]
    }
}

/// The strings in a value printed as GVariant text: `'a'`, `"it's"`, `['a', 'b']`, `@as []`.
fn strings(value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = value.chars();
    while let Some(quote) = chars.find(|c| matches!(c, '\'' | '"')) {
        let mut text = String::new();
        while let Some(c) = chars.next().filter(|c| *c != quote) {
            text.extend(if c == '\\' { chars.next() } else { Some(c) });
        }
        found.push(text);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(changes: &[(&str, &str, &str)]) -> String {
        let defaults = [
            ("", "autoconfig-url", "''"),
            ("", "ignore-hosts", "['localhost', '127.0.0.0/8', '::1']"),
            ("", "mode", "'none'"),
            ("", "use-same-proxy", "true"),
            (".ftp", "host", "''"),
            (".ftp", "port", "0"),
            (".http", "authentication-password", "''"),
            (".http", "authentication-user", "''"),
            (".http", "enabled", "false"),
            (".http", "host", "''"),
            (".http", "port", "8080"),
            (".http", "use-authentication", "false"),
            (".https", "host", "''"),
            (".https", "port", "0"),
            (".socks", "host", "''"),
            (".socks", "port", "0"),
        ];
        defaults
            .iter()
            .map(|(schema, key, default)| {
                let value = changes
                    .iter()
                    .find(|(s, k, _)| (s, k) == (schema, key))
                    .map_or(default, |(_, _, value)| value);
                format!("org.gnome.system.proxy{schema} {key} {value}\n")
            })
            .collect()
    }

    fn env(changes: &[(&str, &str, &str)]) -> Option<Vec<(String, String)>> {
        parse(&settings(changes)).map(|proxy| proxy.env())
    }

    fn pairs(env: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
        Some(
            env.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        )
    }

    const LOCAL: &str = "localhost,.localhost,127.0.0.0/8,::1";

    #[test]
    fn manual_proxies_become_variables() {
        assert_eq!(
            env(&[
                ("", "mode", "'manual'"),
                (".http", "host", "'127.0.0.1'"),
                (".http", "port", "7890"),
                (".https", "host", "'proxy.example.com'"),
                (".https", "port", "7891"),
            ]),
            pairs(&[
                ("http_proxy", "http://127.0.0.1:7890"),
                ("https_proxy", "http://proxy.example.com:7891"),
                ("no_proxy", LOCAL),
            ])
        );
    }

    #[test]
    fn https_uses_the_http_proxy_when_it_has_none() {
        assert_eq!(
            env(&[
                ("", "mode", "'manual'"),
                (".http", "host", "'10.0.0.2'"),
                (".http", "use-authentication", "true"),
                (".http", "authentication-user", "'me@corp'"),
                (".http", "authentication-password", r#""it's a \\ \"key\"""#),
            ]),
            pairs(&[
                (
                    "http_proxy",
                    "http://me%40corp:it%27s%20a%20%5C%20%22key%22@10.0.0.2:8080"
                ),
                (
                    "https_proxy",
                    "http://me%40corp:it%27s%20a%20%5C%20%22key%22@10.0.0.2:8080"
                ),
                ("no_proxy", LOCAL),
            ])
        );
    }

    #[test]
    fn settings_without_a_usable_proxy_change_nothing() {
        let host = (".http", "host", "'127.0.0.1'");
        assert_eq!(env(&[host]), None);
        assert_eq!(env(&[("", "mode", "'auto'"), host]), None);
        assert_eq!(env(&[("", "mode", "'manual'")]), None);
        assert_eq!(
            env(&[
                ("", "mode", "'manual'"),
                (".socks", "host", "'127.0.0.1'"),
                (".socks", "port", "1080"),
            ]),
            None
        );
        assert_eq!(
            env(&[("", "mode", "'manual'"), host, (".http", "port", "0")]),
            None
        );
        assert_eq!(
            env(&[
                ("", "mode", "'manual'"),
                (".http", "host", "'http://127.0.0.1'"),
            ]),
            None
        );
        assert_eq!(parse("No such schema “org.gnome.system.proxy”"), None);
    }

    #[test]
    fn ignored_hosts_mean_the_same_to_every_program() {
        let no_proxy = |hosts| {
            env(&[
                ("", "mode", "'manual'"),
                (".http", "host", "'[::1]'"),
                ("", "ignore-hosts", hosts),
            ])
            .unwrap()
            .pop()
            .unwrap()
            .1
        };
        assert_eq!(
            no_proxy("['*.corp.example', '.lan', 'host', '10.0.0.0/8', '*']"),
            "corp.example,.corp.example,lan,.lan,host,.host,10.0.0.0/8"
        );
        assert_eq!(no_proxy("@as []"), "");
    }
}
