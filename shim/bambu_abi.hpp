// Declarations of the types that cross the libbambu_networking.so boundary.
//
// The plugin exports C-named symbols whose signatures use libstdc++ types
// (std::string, std::function, std::map) by value, so callers must match the
// plugin's C++ ABI exactly. These declarations mirror the plugin ABI for
// version BAMBU_PLUGIN_ABI_VERSION; struct member order and types must not be
// changed, or the plugin will read garbage.
#pragma once

#include <functional>
#include <map>
#include <string>
#include <vector>

#define BAMBU_PLUGIN_ABI_VERSION "02.09.02.50"

namespace BBL {

typedef std::function<void(int online_login, bool login)>                  OnUserLoginFn;
typedef std::function<void(std::string topic_str)>                         OnPrinterConnectedFn;
typedef std::function<void(int status, std::string dev_id, std::string msg)> OnLocalConnectedFn;
typedef std::function<void(int return_code, int reason_code)>              OnServerConnectedFn;
typedef std::function<void(std::string dev_id, std::string msg)>           OnMessageFn;
typedef std::function<void(unsigned http_code, std::string http_body)>     OnHttpErrorFn;
typedef std::function<std::string()>                                       GetCountryCodeFn;
typedef std::function<void(std::string topic)>                             GetSubscribeFailureFn;
typedef std::function<void(int status, int code, std::string msg)>         OnUpdateStatusFn;
typedef std::function<bool()>                                              WasCancelledFn;
typedef std::function<bool(int status, std::string job_info)>              OnWaitFn;
typedef std::function<void(std::string dev_info_json_str)>                 OnMsgArrivedFn;
typedef std::function<void(std::function<void()>)>                         QueueOnMainFn;
typedef std::function<void(std::string url, int status)>                   OnServerErrFn;

// Layout must match the plugin exactly.
struct PrintParams {
    /* basic info */
    std::string dev_id;
    std::string task_name;
    std::string project_name;
    std::string preset_name;
    std::string filename;
    std::string config_filename;
    int         plate_index;
    std::string ftp_folder;
    std::string ftp_file;
    std::string ftp_file_md5;
    std::string nozzle_mapping;
    std::string ams_mapping;
    std::string ams_mapping2;
    std::string ams_mapping_info;
    std::string nozzles_info;
    std::string connection_type;
    std::string comments;
    int         origin_profile_id = 0;
    int         stl_design_id     = 0;
    std::string origin_model_id;
    std::string print_type;
    std::string dst_file;
    std::string dev_name;

    /* access options */
    std::string dev_ip;
    bool        use_ssl_for_ftp;
    bool        use_ssl_for_mqtt;
    std::string username;
    std::string password;

    /* user options */
    bool        task_bed_leveling;
    bool        task_flow_cali;
    bool        task_vibration_cali;
    bool        task_layer_inspect;
    bool        task_record_timelapse;
    bool        task_timelapse_use_internal;
    bool        task_use_ams;
    std::string task_bed_type;
    std::string extra_options;
    int         auto_bed_leveling{0};
    int         auto_flow_cali{0};
    int         auto_offset_cali{0};
    int         extruder_cali_manual_mode{-1};
    bool        task_ext_change_assist;
    bool        try_emmc_print;
    std::string svc_context;
    std::string slicer_uid;
    std::string queue_plate_id;
};

} // namespace BBL

namespace bambu_fn {
using namespace BBL;
typedef std::string (*get_version)(void);
typedef void*       (*create_agent)(std::string log_dir);
typedef int         (*destroy_agent)(void* agent);
typedef int         (*init_log)(void* agent);
typedef int         (*set_config_dir)(void* agent, std::string config_dir);
typedef int         (*set_cert_file)(void* agent, std::string folder, std::string filename);
typedef int         (*set_country_code)(void* agent, std::string country_code);
typedef int         (*start)(void* agent);
typedef int         (*set_on_ssdp_msg_fn)(void* agent, OnMsgArrivedFn fn);
typedef int         (*set_on_user_login_fn)(void* agent, OnUserLoginFn fn);
typedef int         (*set_on_printer_connected_fn)(void* agent, OnPrinterConnectedFn fn);
typedef int         (*set_on_server_connected_fn)(void* agent, OnServerConnectedFn fn);
typedef int         (*set_on_http_error_fn)(void* agent, OnHttpErrorFn fn);
typedef int         (*set_get_country_code_fn)(void* agent, GetCountryCodeFn fn);
typedef int         (*set_on_subscribe_failure_fn)(void* agent, GetSubscribeFailureFn fn);
typedef int         (*set_on_message_fn)(void* agent, OnMessageFn fn);
typedef int         (*set_on_local_connect_fn)(void* agent, OnLocalConnectedFn fn);
typedef int         (*set_queue_on_main_fn)(void* agent, QueueOnMainFn fn);
typedef int         (*set_server_callback)(void* agent, OnServerErrFn fn);
typedef int         (*connect_server)(void* agent);
typedef bool        (*is_server_connected)(void* agent);
typedef int         (*add_subscribe)(void* agent, std::vector<std::string> dev_list);
typedef void        (*enable_multi_machine)(void* agent, bool enable);
typedef int         (*send_message)(void* agent, std::string dev_id, std::string json_str, int qos, int flag);
typedef int         (*change_user)(void* agent, std::string user_info);
typedef bool        (*is_user_login)(void* agent);
typedef int         (*user_logout)(void* agent, bool request);
typedef std::string (*get_user_string)(void* agent);
typedef int         (*set_user_selected_machine)(void* agent, std::string dev_id);
typedef int         (*start_print)(void* agent, PrintParams params, OnUpdateStatusFn update_fn, WasCancelledFn cancel_fn, OnWaitFn wait_fn);
typedef int         (*set_extra_http_header)(void* agent, std::map<std::string, std::string> extra_headers);
typedef int         (*get_user_print_info)(void* agent, unsigned int* http_code, std::string* http_body);
typedef int         (*get_my_token)(void* agent, std::string ticket, unsigned int* http_code, std::string* http_body);
typedef int         (*get_my_profile)(void* agent, std::string token, unsigned int* http_code, std::string* http_body);
} // namespace bambu_fn
