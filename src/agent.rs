//! Safe wrapper over the Bambu network plugin, loaded through the C shim.

use crate::config::{Paths, Region, Settings};
use crate::ffi;
use anyhow::{Context, Result, anyhow, bail};
use std::ffi::{CStr, CString, c_char};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const CERT_NAME: &str = "slicer_base64.cer";
const CERT: &[u8] = include_bytes!("../assets/slicer_base64.cer");
/// Bambu Studio release whose identity we present to the cloud; it ships the plugin ABI we target.
pub const STUDIO_VERSION: &str = "02.09.02.62";

/// Things the plugin reports asynchronously. Every variant is kept, even ones the
/// commands ignore, so `BAMBUPRINT_DEBUG=1` can show the plugin's full event stream.
#[derive(Debug)]
#[allow(dead_code)]
pub enum Event {
    ServerConnected {
        code: i32,
        reason: i32,
    },
    PrinterConnected {
        topic: String,
    },
    Message {
        dev_id: String,
        json: String,
    },
    UserMessage {
        dev_id: String,
        json: String,
    },
    LocalConnect {
        status: i32,
        dev_id: String,
        msg: String,
    },
    HttpError {
        code: i32,
        body: String,
    },
    SubscribeFailure {
        topic: String,
    },
    UserLogin {
        online: i32,
        login: bool,
    },
    PrintStatus {
        stage: i32,
        code: i32,
        info: String,
    },
    PrintWait {
        status: i32,
        job_info: String,
    },
    ServerError {
        url: String,
        status: i32,
    },
    Ssdp {
        json: String,
    },
}

pub struct Agent {
    h: *mut ffi::BpAgent,
}

// The shim serializes its event queue internally, and Bambu Studio itself calls
// the plugin from several threads (UI thread plus job workers).
unsafe impl Send for Agent {}
unsafe impl Sync for Agent {}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).expect("nul bytes removed")
}

/// Takes ownership of a malloc'd string from the shim.
fn take(p: *mut c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { ffi::bp_free(p.cast()) };
    s
}

/// Points OpenSSL at the system CA bundle, as Bambu Studio does at startup.
///
/// The plugin links its own static OpenSSL, whose built-in default CA path does not
/// exist on most distros. Studio sets `SSL_CERT_FILE` to the first distro bundle it
/// finds and the plugin relies on that; without it every plugin HTTPS call fails
/// with "HTTP 0" (MQTT still works, so this is easy to misread as a bad login).
///
/// Must run before any other thread starts.
pub fn configure_ca_bundle() {
    const BUNDLES: &[&str] = &[
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/certs/ca-certificates.crt",
        "/usr/share/ssl/certs/ca-bundle.crt",
        "/usr/local/share/certs/ca-root-nss.crt",
        "/etc/ssl/cert.pem",
        "/etc/ssl/ca-bundle.pem",
    ];
    if std::env::var_os("SSL_CERT_FILE").is_some_and(|p| Path::new(&p).is_file()) {
        return;
    }
    if let Some(bundle) = BUNDLES.iter().find(|b| Path::new(b).is_file()) {
        // SAFETY: called at the top of main, before any threads exist.
        unsafe { std::env::set_var("SSL_CERT_FILE", bundle) };
    }
}

/// The plugin ABI version the shim was compiled against.
pub fn abi_version() -> &'static str {
    unsafe { CStr::from_ptr(ffi::bp_abi_version()) }
        .to_str()
        .unwrap_or("")
}

/// Plugin versions are compatible when their first three components match.
pub fn compatible(version: &str) -> bool {
    version.len() >= 8 && abi_version().len() >= 8 && version[..8] == abi_version()[..8]
}

pub fn debug_enabled() -> bool {
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| {
        std::env::var_os("BAMBUPRINT_DEBUG").is_some_and(|v| !v.is_empty() && v != "0")
    })
}

static LOADED: OnceLock<Result<String, String>> = OnceLock::new();

/// dlopens the plugin (once per process) and returns its version.
pub fn load_plugin(library: &Path) -> Result<String> {
    LOADED
        .get_or_init(|| {
            if !library.exists() {
                return Err(format!(
                    "network plugin not found at {}\nRun `bambuprint plugin install` first.",
                    library.display()
                ));
            }
            let path = cstr(&library.to_string_lossy());
            if unsafe { ffi::bp_load(path.as_ptr()) } != 0 {
                return Err(format!(
                    "cannot load {}: {}",
                    library.display(),
                    take(unsafe { ffi::bp_load_error() })
                ));
            }
            Ok(take(unsafe { ffi::bp_plugin_version() }))
        })
        .clone()
        .map_err(|e| anyhow!(e))
}

/// The HTTP headers Bambu Studio attaches to every cloud request.
pub fn client_headers(device_id: &str) -> Vec<(&'static str, String)> {
    vec![
        ("X-BBL-Client-Type", "slicer".into()),
        ("X-BBL-Client-Name", "BambuStudio".into()),
        ("X-BBL-Client-Version", STUDIO_VERSION.into()),
        ("X-BBL-OS-Type", "linux".into()),
        ("X-BBL-OS-Version", os_version()),
        ("X-BBL-Device-ID", device_id.into()),
        ("X-BBL-Language", "en".into()),
    ]
}

fn os_version() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .and_then(|v| v.trim().split(['-', '+']).next().map(str::to_owned))
        .unwrap_or_else(|| "0.0.0".into())
}

impl Agent {
    /// Loads the plugin and starts an agent the same way Bambu Studio does.
    pub fn open(paths: &Paths, settings: &Settings) -> Result<Agent> {
        let version = load_plugin(&paths.plugin_library())?;
        if !compatible(&version) {
            bail!(
                "installed network plugin is version {version}, but this build needs {}.\nRun `bambuprint plugin install` to replace it.",
                abi_version()
            );
        }

        fs::create_dir_all(&paths.agent_dir)
            .with_context(|| format!("cannot create {}", paths.agent_dir.display()))?;
        // The plugin stores the account token in here with default permissions; keep it private.
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&paths.agent_dir, fs::Permissions::from_mode(0o700))?;
        }
        let cert = paths.agent_dir.join(CERT_NAME);
        if fs::read(&cert).ok().as_deref() != Some(CERT) {
            fs::write(&cert, CERT).with_context(|| format!("cannot write {}", cert.display()))?;
        }

        let dir = cstr(&paths.agent_dir.to_string_lossy());
        let h = unsafe { ffi::bp_agent_create(dir.as_ptr()) };
        if h.is_null() {
            bail!("the network plugin failed to create an agent");
        }
        let agent = Agent { h };
        unsafe {
            ffi::bp_set_config_dir(h, dir.as_ptr());
            ffi::bp_init_log(h);
            ffi::bp_set_cert_file(h, dir.as_ptr(), cstr(CERT_NAME).as_ptr());
        }
        agent.set_headers(&client_headers(&settings.device_id));
        unsafe {
            ffi::bp_install_callbacks(h);
            ffi::bp_enable_multi_machine(h, false);
        }
        agent.set_region(settings.region);
        let rc = unsafe { ffi::bp_start(h) };
        if rc != 0 {
            bail!("the network plugin failed to start (code {rc})");
        }
        Ok(agent)
    }

    fn set_headers(&self, headers: &[(&str, String)]) {
        let keys: Vec<CString> = headers.iter().map(|(k, _)| cstr(k)).collect();
        let vals: Vec<CString> = headers.iter().map(|(_, v)| cstr(v)).collect();
        let kp: Vec<*const c_char> = keys.iter().map(|k| k.as_ptr()).collect();
        let vp: Vec<*const c_char> = vals.iter().map(|v| v.as_ptr()).collect();
        unsafe { ffi::bp_set_extra_http_header(self.h, kp.as_ptr(), vp.as_ptr(), kp.len()) };
    }

    pub fn set_region(&self, region: Region) {
        unsafe { ffi::bp_set_country_code(self.h, cstr(region.country_code()).as_ptr()) };
    }

    pub fn change_user(&self, login_json: &str) -> Result<()> {
        let rc = unsafe { ffi::bp_change_user(self.h, cstr(login_json).as_ptr()) };
        if rc != 0 {
            bail!("the network plugin rejected the login (code {rc})");
        }
        Ok(())
    }

    pub fn is_logged_in(&self) -> bool {
        unsafe { ffi::bp_is_user_login(self.h) }
    }

    pub fn logout(&self) -> i32 {
        unsafe { ffi::bp_user_logout(self.h, true) }
    }

    pub fn user_id(&self) -> String {
        take(unsafe { ffi::bp_get_user_id(self.h) })
    }

    pub fn user_name(&self) -> String {
        take(unsafe { ffi::bp_get_user_name(self.h) })
    }

    pub fn user_nickname(&self) -> String {
        take(unsafe { ffi::bp_get_user_nickname(self.h) })
    }

    pub fn host(&self) -> String {
        take(unsafe { ffi::bp_get_bambulab_host(self.h) })
    }

    /// Fetches the profile for an access token. Returns (http status, body).
    pub fn my_profile(&self, token: &str) -> (i32, u32, String) {
        let mut code = 0u32;
        let mut body: *mut c_char = std::ptr::null_mut();
        let rc =
            unsafe { ffi::bp_get_my_profile(self.h, cstr(token).as_ptr(), &mut code, &mut body) };
        (rc, code, take(body))
    }

    /// Exchanges a browser sign-in ticket for tokens. Returns (plugin code, http status, body).
    pub fn my_token(&self, ticket: &str) -> (i32, u32, String) {
        let mut code = 0u32;
        let mut body: *mut c_char = std::ptr::null_mut();
        let rc =
            unsafe { ffi::bp_get_my_token(self.h, cstr(ticket).as_ptr(), &mut code, &mut body) };
        (rc, code, take(body))
    }

    /// The printers bound to the logged-in account, as the cloud's raw JSON.
    pub fn user_print_info(&self) -> Result<String> {
        let mut code = 0u32;
        let mut body: *mut c_char = std::ptr::null_mut();
        let rc = unsafe { ffi::bp_get_user_print_info(self.h, &mut code, &mut body) };
        let body = take(body);
        if rc == 0 && (200..300).contains(&code) {
            return Ok(body);
        }
        // The plugin reports the HTTP failure detail through its error callback.
        let mut detail = body.trim().to_owned();
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if let Some(Event::HttpError { code: c, body: b }) =
                self.poll(Duration::from_millis(100))
            {
                code = code.max(c as u32);
                if detail.is_empty() {
                    detail = b.trim().to_owned();
                }
            }
        }
        let hint = if code == 401 || code == 403 || code == 0 {
            "\nIf this keeps happening, the saved login may have expired: run `bambuprint login` again."
        } else {
            ""
        };
        bail!("listing printers failed (plugin code {rc}, HTTP {code}) {detail}{hint}")
    }

    pub fn connect_server(&self) -> i32 {
        unsafe { ffi::bp_connect_server(self.h) }
    }

    pub fn is_server_connected(&self) -> bool {
        unsafe { ffi::bp_is_server_connected(self.h) }
    }

    /// Connects to the cloud MQTT broker and waits until it is up.
    pub fn ensure_server_connected(&self, timeout: Duration) -> Result<()> {
        if self.is_server_connected() {
            return Ok(());
        }
        self.connect_server();
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.is_server_connected() {
                return Ok(());
            }
            if let Some(Event::ServerConnected { code, reason }) =
                self.poll(Duration::from_millis(250))
            {
                if code == 5 {
                    bail!("the cloud rejected the saved login; run `bambuprint login` again");
                }
                if code < 0 {
                    bail!(
                        "cannot connect to the Bambu cloud server (code {code}, reason {reason})"
                    );
                }
            }
        }
        if self.is_server_connected() {
            return Ok(());
        }
        bail!("timed out connecting to the Bambu cloud server")
    }

    /// Subscribes to one printer's MQTT reports.
    pub fn select_printer(&self, dev_id: &str) {
        let id = cstr(dev_id);
        let list = [id.as_ptr()];
        unsafe {
            ffi::bp_set_user_selected_machine(self.h, id.as_ptr());
            ffi::bp_add_subscribe(self.h, list.as_ptr(), 1);
        }
    }

    pub fn send_message(&self, dev_id: &str, json: &str) -> i32 {
        unsafe { ffi::bp_send_message(self.h, cstr(dev_id).as_ptr(), cstr(json).as_ptr(), 0, 0) }
    }

    pub fn request_cancel(&self, cancel: bool) {
        unsafe { ffi::bp_request_cancel(self.h, cancel) }
    }

    /// Blocks while the plugin uploads and starts a cloud print.
    pub fn start_print(&self, params: &ffi::BpPrintParams) -> i32 {
        unsafe { ffi::bp_start_print(self.h, params) }
    }

    pub fn poll(&self, timeout: Duration) -> Option<Event> {
        let mut ev = ffi::BpEvent {
            kind: 0,
            a: 0,
            b: 0,
            s1: std::ptr::null_mut(),
            s2: std::ptr::null_mut(),
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        if unsafe { ffi::bp_poll_event(self.h, ms, &mut ev) } == 0 {
            return None;
        }
        let s1 = take(ev.s1);
        let s2 = take(ev.s2);
        let (a, b) = (ev.a, ev.b);
        let event = match ev.kind {
            ffi::EV_SERVER_CONNECTED => Event::ServerConnected { code: a, reason: b },
            ffi::EV_PRINTER_CONNECTED => Event::PrinterConnected { topic: s1 },
            ffi::EV_MESSAGE => Event::Message {
                dev_id: s1,
                json: s2,
            },
            ffi::EV_USER_MESSAGE => Event::UserMessage {
                dev_id: s1,
                json: s2,
            },
            ffi::EV_LOCAL_CONNECT => Event::LocalConnect {
                status: a,
                dev_id: s1,
                msg: s2,
            },
            ffi::EV_HTTP_ERROR => Event::HttpError { code: a, body: s1 },
            ffi::EV_SUBSCRIBE_FAILURE => Event::SubscribeFailure { topic: s1 },
            ffi::EV_USER_LOGIN => Event::UserLogin {
                online: a,
                login: b != 0,
            },
            ffi::EV_PRINT_STATUS => Event::PrintStatus {
                stage: a,
                code: b,
                info: s1,
            },
            ffi::EV_PRINT_WAIT => Event::PrintWait {
                status: a,
                job_info: s1,
            },
            ffi::EV_SERVER_ERROR => Event::ServerError { url: s1, status: a },
            ffi::EV_SSDP => Event::Ssdp { json: s1 },
            other => Event::HttpError {
                code: other,
                body: "unknown event".into(),
            },
        };
        if debug_enabled() {
            eprintln!("[plugin] {event:?}");
        }
        Some(event)
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        unsafe { ffi::bp_agent_destroy(self.h) };
    }
}
