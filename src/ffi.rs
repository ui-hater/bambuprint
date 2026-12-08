//! Raw bindings to the C shim in `shim/shim.cpp`.

use std::ffi::{c_char, c_int, c_uint, c_void};

#[repr(C)]
pub struct BpAgent {
    _private: [u8; 0],
}

#[repr(C)]
pub struct BpEvent {
    pub kind: c_int,
    pub a: c_int,
    pub b: c_int,
    pub s1: *mut c_char,
    pub s2: *mut c_char,
}

#[repr(C)]
pub struct BpPrintParams {
    pub dev_id: *const c_char,
    pub task_name: *const c_char,
    pub project_name: *const c_char,
    pub preset_name: *const c_char,
    pub filename: *const c_char,
    pub config_filename: *const c_char,
    pub plate_index: c_int,
    pub ams_mapping: *const c_char,
    pub ams_mapping2: *const c_char,
    pub ams_mapping_info: *const c_char,
    pub nozzles_info: *const c_char,
    pub connection_type: *const c_char,
    pub print_type: *const c_char,
    pub dev_name: *const c_char,
    pub task_bed_type: *const c_char,
    pub task_bed_leveling: bool,
    pub task_flow_cali: bool,
    pub task_vibration_cali: bool,
    pub task_layer_inspect: bool,
    pub task_record_timelapse: bool,
    pub task_use_ams: bool,
    pub auto_bed_leveling: c_int,
    pub auto_flow_cali: c_int,
    pub auto_offset_cali: c_int,
}

pub const EV_SERVER_CONNECTED: c_int = 1;
pub const EV_PRINTER_CONNECTED: c_int = 2;
pub const EV_MESSAGE: c_int = 3;
pub const EV_USER_MESSAGE: c_int = 4;
pub const EV_LOCAL_CONNECT: c_int = 5;
pub const EV_HTTP_ERROR: c_int = 6;
pub const EV_SUBSCRIBE_FAILURE: c_int = 7;
pub const EV_USER_LOGIN: c_int = 8;
pub const EV_PRINT_STATUS: c_int = 9;
pub const EV_PRINT_WAIT: c_int = 10;
pub const EV_SERVER_ERROR: c_int = 11;
pub const EV_SSDP: c_int = 12;

unsafe extern "C" {
    pub fn bp_load(path: *const c_char) -> c_int;
    pub fn bp_load_error() -> *mut c_char;
    pub fn bp_abi_version() -> *const c_char;
    pub fn bp_free(p: *mut c_void);
    pub fn bp_plugin_version() -> *mut c_char;

    pub fn bp_agent_create(log_dir: *const c_char) -> *mut BpAgent;
    pub fn bp_agent_destroy(h: *mut BpAgent);

    pub fn bp_set_config_dir(h: *mut BpAgent, dir: *const c_char) -> c_int;
    pub fn bp_init_log(h: *mut BpAgent) -> c_int;
    pub fn bp_set_cert_file(h: *mut BpAgent, folder: *const c_char, name: *const c_char) -> c_int;
    pub fn bp_set_extra_http_header(
        h: *mut BpAgent,
        keys: *const *const c_char,
        vals: *const *const c_char,
        n: usize,
    ) -> c_int;
    pub fn bp_set_country_code(h: *mut BpAgent, code: *const c_char) -> c_int;
    pub fn bp_install_callbacks(h: *mut BpAgent) -> c_int;
    pub fn bp_start(h: *mut BpAgent) -> c_int;
    pub fn bp_connect_server(h: *mut BpAgent) -> c_int;
    pub fn bp_is_server_connected(h: *mut BpAgent) -> bool;

    pub fn bp_change_user(h: *mut BpAgent, json: *const c_char) -> c_int;
    pub fn bp_is_user_login(h: *mut BpAgent) -> bool;
    pub fn bp_user_logout(h: *mut BpAgent, request: bool) -> c_int;
    pub fn bp_get_user_id(h: *mut BpAgent) -> *mut c_char;
    pub fn bp_get_user_name(h: *mut BpAgent) -> *mut c_char;
    pub fn bp_get_user_nickname(h: *mut BpAgent) -> *mut c_char;
    pub fn bp_get_bambulab_host(h: *mut BpAgent) -> *mut c_char;
    pub fn bp_get_my_profile(
        h: *mut BpAgent,
        token: *const c_char,
        http_code: *mut c_uint,
        body: *mut *mut c_char,
    ) -> c_int;
    pub fn bp_get_my_token(
        h: *mut BpAgent,
        ticket: *const c_char,
        http_code: *mut c_uint,
        body: *mut *mut c_char,
    ) -> c_int;
    pub fn bp_get_user_print_info(
        h: *mut BpAgent,
        http_code: *mut c_uint,
        body: *mut *mut c_char,
    ) -> c_int;

    pub fn bp_enable_multi_machine(h: *mut BpAgent, enable: bool);
    pub fn bp_set_user_selected_machine(h: *mut BpAgent, dev_id: *const c_char) -> c_int;
    pub fn bp_add_subscribe(h: *mut BpAgent, devs: *const *const c_char, n: usize) -> c_int;
    pub fn bp_send_message(
        h: *mut BpAgent,
        dev_id: *const c_char,
        json: *const c_char,
        qos: c_int,
        flag: c_int,
    ) -> c_int;

    pub fn bp_poll_event(h: *mut BpAgent, timeout_ms: c_int, out: *mut BpEvent) -> c_int;
    pub fn bp_request_cancel(h: *mut BpAgent, cancel: bool);
    pub fn bp_start_print(h: *mut BpAgent, params: *const BpPrintParams) -> c_int;
}
