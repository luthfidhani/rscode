//! request.rs `send` through curl. Without a session proxy curl takes the proxy variables (`https_proxy`,
//! `no_proxy`), which is where Chromium on Linux reads the system proxy outside GNOME and KDE.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, bail};

use super::{Request, Response, SessionProxy};

/// proxy-agent asks only when neither `http.proxy` nor the proxy variables name a proxy, the sources of the session
/// proxy and of Chromium's Linux system proxy outside GNOME and KDE.
#[cfg(target_os = "linux")]
pub(super) fn resolve_proxy_with(_url: &str, _proxy: Option<&SessionProxy>) -> Option<String> {
    Some("DIRECT".to_owned())
}

// shortcut: no GSS-API binding on Linux, so proxies that need Kerberos fail; link libgssapi_krb5 as macos.rs links GSS.
#[cfg(target_os = "linux")]
pub(super) fn lookup_kerberos_authorization(_spn: &str) -> anyhow::Result<String> {
    bail!("Kerberos is not available on Linux")
}

pub(super) fn send(options: &Request, proxy: Option<&SessionProxy>, proxy_authorization: Option<&str>) -> anyhow::Result<Response> {
    let headers = HeaderFile::write(options.headers, proxy_authorization)?;
    let mut curl = command(options, proxy, headers.as_ref().map(|headers| headers.0.as_path()));
    let mut child = curl.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("curl")?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    if let Some(body) = options.body {
        stdin.write_all(body).context("curl")?;
    }
    drop(stdin);
    let output = child.wait_with_output().context("curl")?;
    drop(headers);
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let mut body = output.stdout;
    let status = body.split_off(body.len().saturating_sub(3));
    let status = std::str::from_utf8(&status).ok().and_then(|status| status.parse().ok()).context("curl gave no status")?;
    Ok(Response { status, body })
}

/// curl's command line. The headers come from the config file `headers`: a command line is visible to every user of
/// the machine, and a header may carry a token.
fn command(options: &Request, proxy: Option<&SessionProxy>, headers: Option<&Path>) -> Command {
    let mut curl = Command::new("curl");
    crate::hide_console(&mut curl);
    // NSURLSession's timeout is an idle timeout: give up when no byte arrived for that long.
    let idle = options.timeout.as_secs().max(1).to_string();
    curl.args(["--silent", "--show-error", "--location", "--compressed", "--connect-timeout", &idle, "--speed-limit", "1", "--speed-time", &idle]);
    // requestService.ts follows a redirect over http or https only; an https request never drops to http.
    curl.args(["--proto-redir", if options.url.starts_with("https://") { "=https" } else { "=http,https" }]);
    curl.args(["--request", options.method, "--write-out", "%{http_code}"]);
    if let Some(headers) = headers {
        // A relative ASCII name: a curl.exe built without Unicode reads arguments in the ANSI code page, which may not
        // spell a non-ASCII %TEMP%.
        curl.current_dir(headers.parent().expect("the header file is in a folder"));
        curl.arg("--config").arg(headers.file_name().expect("the header file has a name"));
    }
    if let Some(proxy) = proxy {
        let (scheme, address) = proxy.rules.split_once("://").unwrap_or(("http", &proxy.rules));
        // Chromium's `socks` is SOCKS4.
        let scheme = if scheme == "socks" { "socks4" } else { scheme };
        curl.arg("--proxy").arg(if address.is_empty() { String::new() } else { format!("{scheme}://{address}") });
        curl.arg("--noproxy").arg(no_proxy(&proxy.bypass_rules, options.url));
    }
    if options.body.is_some() {
        curl.args(["--data-binary", "@-"]);
    }
    curl.arg("--url").arg(options.url);
    curl
}

/// A curl config file with the request's headers and the proxy's authorization, readable only by the user (in
/// `XDG_RUNTIME_DIR` when there is one), removed when dropped.
struct HeaderFile(PathBuf);

impl HeaderFile {
    fn write(headers: &[(&str, &str)], proxy_authorization: Option<&str>) -> anyhow::Result<Option<HeaderFile>> {
        if headers.is_empty() && proxy_authorization.is_none() {
            return Ok(None);
        }
        let mut config = String::new();
        let mut lines: Vec<(&str, &str, &str)> = headers.iter().map(|(name, value)| ("header", *name, *value)).collect();
        lines.extend(proxy_authorization.map(|authorization| ("proxy-header", "Proxy-Authorization", authorization)));
        for (option, name, value) in lines {
            // Node's http refuses these (ERR_INVALID_CHAR); curl would end the header there.
            if format!("{name}{value}").contains(['\r', '\n', '\0']) {
                bail!("Invalid character in header content [\"{name}\"]");
            }
            let line = format!("{name}: {value}").replace('\\', "\\\\").replace('"', "\\\"");
            config.push_str(&format!("{option} = \"{line}\"\n"));
        }
        let folder = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|folder| folder.is_dir()).unwrap_or_else(std::env::temp_dir);
        let path = folder.join(format!("curl-headers-{:016x}", getrandom::u64().expect("the OS random source is readable")));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path).with_context(|| format!("creating {}", path.display()))?;
        let header_file = HeaderFile(path);
        file.write_all(config.as_bytes()).with_context(|| format!("writing {}", header_file.0.display()))?;
        Ok(Some(header_file))
    }
}

impl Drop for HeaderFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// curl's `--noproxy` for Chromium's bypass rules. curl has no `<local>` (a host name without a dot, not an IP
/// literal), so the request's own host joins the list when it is one.
fn no_proxy(bypass_rules: &str, url: &str) -> String {
    let mut hosts: Vec<&str> = bypass_rules.split(',').map(str::trim).filter(|rule| !rule.is_empty() && *rule != "<local>").collect();
    let host = url_host(url);
    if bypass_rules.split(',').any(|rule| rule.trim() == "<local>") && !host.is_empty() && !host.contains(['.', ':', '[']) {
        hosts.push(host);
    }
    hosts.join(",")
}

/// The host of `scheme://user@host:port/path`; an IPv6 literal gives `[`.
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    host.split(':').next().unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::{HeaderFile, Request, SessionProxy, command, no_proxy};

    fn arguments(curl: &std::process::Command) -> Vec<String> {
        curl.get_args().map(|argument| argument.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn no_header_is_on_curl_s_command_line() {
        let headers = [("Authorization", "Bearer secret-token"), ("Quote", "a \"b\" \\ c")];
        let request = Request { headers: &headers, ..Request::get("https://example.com/") };
        let file = HeaderFile::write(request.headers, Some("Basic proxy-secret")).unwrap().unwrap();
        let proxy = SessionProxy { rules: "http://proxy:8080".into(), bypass_rules: String::new() };
        let curl = command(&request, Some(&proxy), Some(&file.0));
        let arguments = arguments(&curl);
        assert!(!arguments.iter().any(|argument| argument.contains("secret") || argument.contains("Quote")), "{arguments:?}");
        let name = file.0.file_name().unwrap().to_string_lossy();
        assert!(name.is_ascii() && arguments.windows(2).any(|pair| pair[0] == "--config" && pair[1] == name), "{arguments:?}");
        assert_eq!(curl.get_current_dir(), file.0.parent());
        let config = std::fs::read_to_string(&file.0).unwrap();
        assert_eq!(config, "header = \"Authorization: Bearer secret-token\"\nheader = \"Quote: a \\\"b\\\" \\\\ c\"\nproxy-header = \"Proxy-Authorization: Basic proxy-secret\"\n");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file.0).unwrap().permissions()) & 0o777, 0o600);
        let path = file.0.clone();
        drop(file);
        assert!(!path.exists());
        assert!(HeaderFile::write(&[], None).unwrap().is_none());
    }

    /// Node's http refuses a header with a line break or NUL (`ERR_INVALID_CHAR`).
    #[test]
    fn a_line_break_in_a_header_is_refused() {
        for (headers, proxy_authorization) in [(&[("X", "a\r\nX-Evil: 1")][..], None), (&[("X\n", "a")][..], None), (&[][..], Some("Basic a\0"))] {
            let error = HeaderFile::write(headers, proxy_authorization).err().expect("refused").to_string();
            assert!(error.starts_with("Invalid character in header content"), "{error}");
        }
    }

    #[test]
    fn a_redirect_of_an_https_request_stays_on_https() {
        let redirect = |url| arguments(&command(&Request::get(url), None, None)).windows(2).find(|pair| pair[0] == "--proto-redir").map(|pair| pair[1].clone());
        assert_eq!(redirect("https://example.com/"), Some("=https".to_owned()));
        assert_eq!(redirect("http://example.com/"), Some("=http,https".to_owned()));
    }

    #[test]
    fn local_bypasses_hosts_without_a_dot() {
        assert_eq!(no_proxy("a.example,<local>", "http://intranet:8080/x"), "a.example,intranet");
        assert_eq!(no_proxy("a.example,<local>", "https://user@www.example.com/"), "a.example");
        assert_eq!(no_proxy("<local>", "http://[::1]:3000/"), "");
        assert_eq!(no_proxy("a.example", "http://intranet/"), "a.example");
    }
}
