//! Signing in to Bambu Cloud.
//!
//! Bambu Studio signs in through a web page (embedded, or the system browser
//! for Google/Apple accounts) that hands the resulting
//! token to the plugin with `change_user`. We get the same token from Bambu's
//! account API and hand it over the same way; from then on the plugin keeps the
//! session in its own config file.

use crate::agent::Agent;
use crate::config::{Region, Settings};
use crate::plugin::http_client;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct LoginResponse {
    access_token: String,
    refresh_token: String,
    expires_in: Option<Value>,
    refresh_expires_in: Option<Value>,
    login_type: String,
    tfa_key: String,
    error: Option<String>,
}

pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_in: String,
    pub refresh_expires_in: String,
}

fn num_str(v: &Option<Value>) -> String {
    match v {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "7776000".into(),
    }
}

fn prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn post_login(
    client: &reqwest::blocking::Client,
    region: Region,
    body: Value,
) -> Result<LoginResponse> {
    let resp = client
        .post(format!("{}/v1/user-service/user/login", region.api_base()))
        .json(&body)
        .send()
        .context("cannot reach the Bambu login service")?;
    let status = resp.status();
    let text = resp.text()?;
    let parsed: LoginResponse = serde_json::from_str(&text).unwrap_or_default();
    if !status.is_success() {
        let reason = parsed
            .error
            .unwrap_or_else(|| text.trim().chars().take(300).collect());
        bail!("login failed (HTTP {}): {reason}", status.as_u16());
    }
    Ok(parsed)
}

/// Signs in with email and password, asking for an emailed code or 2FA code when the account needs one.
pub fn password_login(settings: &Settings, email: &str, password: &str) -> Result<Tokens> {
    let client = http_client(settings)?;
    let region = settings.region;
    let mut resp = post_login(
        &client,
        region,
        json!({ "account": email, "password": password, "apiError": "" }),
    )?;

    match resp.login_type.as_str() {
        "verifyCode" => {
            client
                .post(format!(
                    "{}/v1/user-service/user/sendemail/code",
                    region.api_base()
                ))
                .json(&json!({ "email": email, "type": "codeLogin" }))
                .send()
                .context("cannot request a verification code")?
                .error_for_status()
                .context("Bambu refused to send a verification code")?;
            let code = prompt(&format!(
                "Bambu emailed a verification code to {email}. Code: "
            ))?;
            resp = post_login(&client, region, json!({ "account": email, "code": code }))?;
        }
        "tfa" => {
            let code = prompt("Two-factor code from your authenticator app: ")?;
            let r = client
                .post(format!("{}/api/sign-in/tfa", region.web_base()))
                .json(&json!({ "tfaKey": resp.tfa_key, "tfaCode": code }))
                .send()
                .context("cannot reach the two-factor sign-in service")?;
            let status = r.status();
            let token = r
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|c| {
                    c.strip_prefix("token=")
                        .map(|rest| rest.split(';').next().unwrap_or("").to_owned())
                });
            match token {
                Some(t) if !t.is_empty() => {
                    resp = LoginResponse {
                        access_token: t,
                        ..Default::default()
                    };
                }
                _ => bail!("two-factor sign-in failed (HTTP {})", status.as_u16()),
            }
        }
        _ => {}
    }

    if resp.access_token.is_empty() {
        bail!(
            "login did not return a token (login type {:?})",
            resp.login_type
        );
    }
    Ok(Tokens {
        access: resp.access_token,
        refresh: resp.refresh_token,
        expires_in: num_str(&resp.expires_in),
        refresh_expires_in: num_str(&resp.refresh_expires_in),
    })
}

pub fn token_login(access: String, refresh: Option<String>) -> Tokens {
    Tokens {
        access,
        refresh: refresh.unwrap_or_default(),
        expires_in: "7776000".into(),
        refresh_expires_in: "7776000".into(),
    }
}

#[derive(Deserialize)]
struct Profile {
    uid: Value,
    #[serde(default)]
    name: String,
    #[serde(default)]
    account: String,
    #[serde(default)]
    avatar: String,
}

/// Looks up the account behind the token, then hands the session to the plugin.
pub fn activate(agent: &Agent, settings: &Settings, tokens: &Tokens) -> Result<()> {
    let (rc, code, body) = agent.my_profile(&tokens.access);
    if crate::agent::debug_enabled() {
        eprintln!(
            "[plugin] get_my_profile -> rc {rc}, HTTP {code}, {} bytes",
            body.len()
        );
    }
    let body = if rc == 0 && (200..300).contains(&code) {
        body
    } else {
        // Fall back to asking the API directly if the plugin call is unavailable.
        let r = http_client(settings)?
            .get(format!(
                "{}/v1/user-service/my/profile",
                settings.region.api_base()
            ))
            .bearer_auth(&tokens.access)
            .send()
            .context("cannot fetch the account profile")?;
        let status = r.status();
        let text = r.text()?;
        if !status.is_success() {
            bail!(
                "the token was not accepted (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            );
        }
        text
    };
    let profile: Profile = serde_json::from_str(&body).context("unexpected profile response")?;
    let uid = match &profile.uid {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };

    let login = json!({
        "command": "user_login",
        "data": {
            "token": tokens.access,
            "refresh_token": tokens.refresh,
            "expires_in": tokens.expires_in,
            "refresh_expires_in": tokens.refresh_expires_in,
            "user": {
                "uid": uid,
                "name": profile.name,
                "account": profile.account,
                "avatar": profile.avatar,
            }
        }
    });
    agent.change_user(&login.to_string())?;
    if !agent.is_logged_in() {
        bail!("the network plugin did not accept the session");
    }
    Ok(())
}

/// Port Bambu Studio listens on for the browser sign-in callback.
const CALLBACK_PORT: u16 = 13618;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TicketTokens {
    access_token: String,
    refresh_token: String,
    expires_in: Option<Value>,
    refresh_expires_in: Option<Value>,
}

/// Opens Bambu's sign-in page in a browser (any method works there, including
/// Google and Apple) and waits for it to hand a sign-in ticket back to us on
/// localhost, exactly as Bambu Studio's "sign in with browser" does.
pub fn browser_login(agent: &Agent, settings: &Settings, browser: &str) -> Result<()> {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
    use std::time::{Duration, Instant};

    let v4 = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, CALLBACK_PORT))).with_context(|| {
        format!("cannot listen on localhost:{CALLBACK_PORT} for the sign-in callback (is Bambu Studio running? close it and retry)")
    })?;
    // "localhost" may resolve to ::1 first; listen there too when possible.
    let v6 = TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, CALLBACK_PORT))).ok();
    v4.set_nonblocking(true)?;
    if let Some(l) = &v6 {
        l.set_nonblocking(true)?;
    }

    let url = sign_in_url(&agent.host(), settings.region)?;
    open_browser(browser, &url);
    eprintln!("Sign in to Bambu Lab in the browser window (Google, Apple and email all work).");
    eprintln!("If no browser opened, visit:\n  {url}\nWaiting for sign-in (Ctrl-C to abort) ...");

    let deadline = Instant::now() + Duration::from_secs(600);
    while Instant::now() < deadline {
        let conn = match v4.accept() {
            Ok((s, _)) => Some(s),
            Err(_) => v6.as_ref().and_then(|l| l.accept().ok()).map(|(s, _)| s),
        };
        let Some(mut stream) = conn else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let Some(target) = read_request_target(&mut stream) else {
            continue;
        };
        let params = query_params(&target);
        let get = |k: &str| {
            params
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty())
        };

        let ticket = get("ticket");
        let direct = get("access_token");
        if ticket.is_none() && direct.is_none() {
            respond(&mut stream, "404 Not Found", None, "Not found");
            continue;
        }

        let result = (|| -> Result<()> {
            let tokens = match (ticket, direct) {
                (Some(ticket), _) => exchange_ticket(agent, &ticket)?,
                (None, Some(access)) => Tokens {
                    access,
                    refresh: get("refresh_token").unwrap_or_default(),
                    expires_in: get("expires_in").unwrap_or_else(|| "7776000".into()),
                    refresh_expires_in: get("refresh_expires_in")
                        .unwrap_or_else(|| "7776000".into()),
                },
                _ => unreachable!(),
            };
            activate(agent, settings, &tokens)
        })();

        let redirect =
            get("redirect_url").filter(|u| u.starts_with("https://") || u.starts_with("http://"));
        let outcome = if result.is_ok() { "success" } else { "fail" };
        match redirect {
            Some(r) => {
                let sep = if r.contains('?') { '&' } else { '?' };
                respond(
                    &mut stream,
                    "302 Found",
                    Some(&format!("{r}{sep}result={outcome}")),
                    "",
                );
            }
            None => respond(
                &mut stream,
                "200 OK",
                None,
                if result.is_ok() {
                    "Signed in to bambuprint. You can close this tab."
                } else {
                    "Sign-in failed; see the terminal."
                },
            ),
        }
        return result;
    }
    bail!("timed out waiting for the browser sign-in")
}

/// The URL Bambu's own sign-in page opens for an external-browser login.
fn sign_in_url(host: &str, region: Region) -> Result<String> {
    let host = if host.is_empty() {
        region.web_base()
    } else {
        host.trim_end_matches('/')
    };
    let base_url = format!("http://localhost:{CALLBACK_PORT}");
    let callback = reqwest::Url::parse_with_params(
        &format!("{host}/sign-in/callback"),
        [
            ("openBy", "studio"),
            ("from", "studio"),
            ("source", "portal"),
            ("locale", "en"),
            // Must be exactly http://localhost:<port>: the callback page only hands
            // credentials to such URLs. Without slicerLoginType=ticket it sends the
            // tokens themselves; a ticket (exchanged via the plugin) is handled too.
            ("redirect_url", base_url.as_str()),
        ],
    )?;
    let url = reqwest::Url::parse_with_params(
        &format!("{host}/sign-in"),
        [
            ("from", "studio"),
            ("source", "portal"),
            ("to", callback.as_str()),
        ],
    )?;
    Ok(url.into())
}

fn open_browser(browser: &str, url: &str) {
    use std::process::{Command, Stdio};
    let spawn = |prog: &str| {
        Command::new(prog)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    };
    if !browser.is_empty() && spawn(browser) {
        return;
    }
    if browser != "xdg-open" && spawn("xdg-open") {
        eprintln!("(could not start {browser:?}; opened your default browser instead)");
    }
}

fn exchange_ticket(agent: &Agent, ticket: &str) -> Result<Tokens> {
    let (rc, code, body) = agent.my_token(ticket);
    if crate::agent::debug_enabled() {
        eprintln!(
            "[plugin] get_my_token -> rc {rc}, HTTP {code}, {} bytes",
            body.len()
        );
    }
    if rc < 0 || body.trim().is_empty() {
        bail!(
            "Bambu did not accept the sign-in ticket (plugin code {rc}, HTTP {code}) {}",
            body.trim()
        );
    }
    let t: TicketTokens = serde_json::from_str(&body).context("unexpected token response")?;
    if t.access_token.is_empty() {
        bail!("the sign-in ticket did not yield a token: {}", body.trim());
    }
    Ok(Tokens {
        access: t.access_token,
        refresh: t.refresh_token,
        expires_in: num_str(&t.expires_in),
        refresh_expires_in: num_str(&t.refresh_expires_in),
    })
}

/// Reads an HTTP request head and returns its target ("/path?query").
fn read_request_target(stream: &mut std::net::TcpStream) -> Option<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 32 * 1024 {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf);
    let mut parts = head.lines().next()?.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    (method == "GET").then(|| target.to_owned())
}

fn query_params(target: &str) -> Vec<(String, String)> {
    reqwest::Url::parse(&format!("http://localhost{target}"))
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

fn respond(stream: &mut std::net::TcpStream, status: &str, location: Option<&str>, body: &str) {
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(loc) = location {
        resp.push_str(&format!("Location: {loc}\r\n"));
    }
    resp.push_str("\r\n");
    resp.push_str(body);
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_studio_sign_in_url() {
        let url = sign_in_url("https://bambulab.com", Region::Global).unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert_eq!(parsed.path(), "/sign-in");
        let to = parsed
            .query_pairs()
            .find(|(k, _)| k == "to")
            .unwrap()
            .1
            .into_owned();
        let cb = reqwest::Url::parse(&to).unwrap();
        assert_eq!(
            cb.as_str().split('?').next().unwrap(),
            "https://bambulab.com/sign-in/callback"
        );
        let q: Vec<(String, String)> = cb
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(q.contains(&("redirect_url".into(), "http://localhost:13618".into())));
        assert!(q.contains(&("from".into(), "studio".into())));
        assert!(q.contains(&("openBy".into(), "studio".into())));
    }

    #[test]
    fn parses_callback_query() {
        let p = query_params("/?ticket=abc%2B1&redirect_url=https%3A%2F%2Fbambulab.com%2Fdone");
        assert_eq!(p[0], ("ticket".into(), "abc+1".into()));
        assert_eq!(p[1].1, "https://bambulab.com/done");
    }
}
