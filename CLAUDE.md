# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

`bambuprint` is a Rust CLI (clap) that slices models and prints them on Bambu Lab printers through Bambu
Cloud. Cloud access goes through Bambu's proprietary network plugin, `libbambu_networking.so`, which is
downloaded at runtime. Slicing shells out to Bambu Studio's headless CLI, which `slicer install` downloads
and unpacks from the AppImage. Linux only.

## Commands

```sh
cargo build                         # also compiles shim/shim.cpp via build.rs (needs g++/libstdc++)
cargo test                          # unit tests; no network or plugin needed
cargo test presets::tests::flattens_like_studio   # a single test
cargo clippy --all-targets          # kept at zero warnings
cargo fmt
```

For manual end-to-end runs, isolate state from the real `~/.config` and `~/.local/share` with XDG variables:

```sh
XDG_CONFIG_HOME=/tmp/bp/config XDG_DATA_HOME=/tmp/bp/data ./target/debug/bambuprint plugin install
XDG_CONFIG_HOME=/tmp/bp/config XDG_DATA_HOME=/tmp/bp/data ./target/debug/bambuprint slicer install
```

Set `BAMBUPRINT_DEBUG=1` to log every plugin event, plus the results of `get_my_token` and `get_my_profile`.

## Architecture

### Plugin boundary (the fragile part)

The plugin exports `bambu_network_*` symbols whose signatures pass `std::string`, `std::function`, `std::map`
and structs **by value**, so only C++ compiled against the same libstdc++ ABI can call them.

- `shim/bambu_abi.hpp` re-declares the plugin's types and function pointer typedefs. `PrintParams` must match
  the plugin's member order and types exactly, or the plugin reads garbage.
- `shim/shim.cpp` dlopens the plugin and exposes an `extern "C"` API (`bp_*`). It catches every C++ exception.
  Every plugin callback only pushes onto an event queue that Rust drains with `bp_poll_event`, so Rust never runs
  on plugin threads. The plugin's `queue_on_main` work runs on a dedicated thread that stands in for Studio's UI
  thread.
- `src/ffi.rs` holds the raw bindings. `src/agent.rs` is the safe `Agent` wrapper (`Event` enum, `poll`).
- The ABI is pinned by `BAMBU_PLUGIN_ABI_VERSION` (currently `02.09.02.50`). `agent::compatible` refuses
  plugins whose first three version components differ. `plugin install` asks Bambu's update API for the
  matching `XX.YY.ZZ.00` line. To support a new plugin release, update `bambu_abi.hpp` from Bambu Studio's
  `src/slic3r/Utils/bambu_networking.hpp` and `NetworkAgent.hpp` (GitHub `bambulab/BambuStudio`). Adding a
  plugin call means touching all four layers: hpp typedef, shim function, `ffi.rs`, then `agent.rs`.
- `Agent::open` replicates Studio's init order (`GUI_App.cpp`): create_agent → set_config_dir → init_log →
  set_cert_file (embedded `assets/slicer_base64.cer`) → extra HTTP headers (we present as Bambu Studio
  `STUDIO_VERSION`) → callbacks → country code → start. Opening takes several seconds.
- The plugin persists the login session in `<data>/agent/BambuNetworkEngine.conf`. Logout deletes that file.
- **CA bundle:** the plugin's static OpenSSL has no usable default CA path on most distros. Bambu Studio sets
  `SSL_CERT_FILE` to the distro bundle at startup, and the plugin relies on that. Without it, every plugin
  HTTPS call (printer list, profile, token) returns `-1` / `HTTP 0`, while MQTT still works.
  `agent::configure_ca_bundle()` does the same thing first thing in `main`.
- **Exit:** the plugin's static destructors corrupt the heap at process exit. glibc aborts with "corrupted
  double-linked list", or the process deadlocks in malloc, even in a pure C++ host after a clean
  `destroy_agent`. `main` therefore ends with `libc::_exit` after agents are dropped. Never use
  `std::process::exit`.
- **stdout:** the plugin prints chatter (`use_count = 4`) to fd 1. `out::init()` points fd 1 at stderr and keeps
  the real stdout for bambuprint's own output. Use `outln!`, not `println!`, so `--json` output stays clean.
- The cloud's device list uses `dev_name` and `dev_online` (`Printer` accepts these as serde aliases).
- The plugin's HTTP helpers (`get_my_profile`, `get_my_token`, `get_user_print_info`) return `-1` / `HTTP 0` on
  any rejection, so you can't tell a bad token from a transport failure. `auth::activate` falls back to calling
  `/v1/user-service/my/profile` directly over HTTP.

### Login (`src/auth.rs`)

All three paths end in `activate`, which looks up the profile and then calls `change_user` with
`{"command":"user_login","data":{token, refresh_token, expires_in, refresh_expires_in, user:{uid,name,account,avatar}}}`.

- **Browser sign-in (default)**: listens on `localhost:13618` (Studio's port), then opens Firefox at
  `bambulab.com/sign-in?from=studio&source=portal&to=<…/sign-in/callback?openBy=studio&from=studio&redirect_url=http://localhost:13618>`.
  Bambu's callback page only hands credentials back if `redirect_url` is exactly `http://localhost:<port>`.
  It sends either `access_token`/`refresh_token` directly, or a `ticket` (exchanged via the plugin's
  `get_my_token`); both are handled. This is required for Google- and Apple-linked accounts.
- **Password (`--password`)**: Bambu's `/v1/user-service/user/login`, including the email-code and TFA branches.
- **Token (`--token`)**: uses an existing access token directly.

### Slicing (`src/slice.rs`, `src/studio.rs`, `src/presets.rs`)

- Studio CLI gotcha: boolean options (`--allow-newer-file`, `--enable-timelapse`, `--min-save`) take **no
  value**, while int options (`--slice N`, `--arrange 1`) do. A stray value is treated as an input file.
- `--export-3mf` is joined onto `--outputdir`, and Studio leaves `plate_N.gcode` and `result.json` there. The
  wrapper slices into a scratch dir and moves only the 3MF. Error text comes from `result.json`
  (`return_code`, `error_string`).
- **The Studio CLI does not resolve preset inheritance.** Given raw system presets from
  `resources/profiles/BBL`, it silently uses generic defaults (200 mm bed, placeholder start G-code): unsafe
  output. It expects flattened `machine_full/`, `process_full/` and `filament_full/` folders, which Bambu doesn't
  ship. `presets::generate` builds them by merging parent → each `include` template → own keys (Studio's order,
  from `PresetBundle.cpp`). It also writes `bambuprint-index.json`, which the setup menus read.
- For the managed install (`<data>/bambu-studio`), these folders go inside Studio's own resources dir, so the
  CLI also finds `machine_full/<printer_model>.json` and fills in `printer_model_id` in the output. Other
  installs use `<data>/presets`. They are regenerated when the bundle version or `presets::FORMAT` changes.
- **Build plate** (`--curr-bed-type "Textured PEI Plate"`) must be set at slice time: it picks the bed
  temperature. Without it Studio defaults to Cool Plate (35 °C on PLA). Order: `--plate-type`, then
  `Settings.plate_type`, then the model's `default_bed_type` (stored in the presets index). The task's
  `bed_type` code is read back from the sliced `plate_N.json`. `threemf::PLATES` holds the name↔code list.
- Plain models (STL/STEP) use the presets saved by `setup` unless `--machine`/`--process`/`--filament` are
  given, and are always auto-arranged. `.3mf` projects keep their embedded settings.

### Printing (`src/print.rs`, `src/printers.rs`, `src/threemf.rs`)

- `print` slices if needed, then:
  1. reads plate and filament info from the 3MF (`Metadata/slice_info.config`, `plate_N.json`, `project_settings.config`);
  2. resolves the printer from the bound-device list;
  3. reads the printer's live status over MQTT (`fetch_status`: subscribe, then send `pushall`);
  4. maps filaments to AMS trays;
  5. calls the plugin's `start_print` on a worker thread while the main thread polls progress events (Ctrl-C cancels).
- AMS mapping is serialized the way Studio's `SelectMachine.cpp` does it:
  - `ams_mapping`: an array of tray ids, `-1` for unused filaments or the external spool;
  - `ams_mapping2`: `{ams_id, slot_id}` per filament, `255/255` when unused, `254` for the external spool;
  - `ams_mapping_info`.
  A global tray id is AMS unit × 4 + tray; AMS HT units use ids 128+.
- `AmsMode` (`auto`, `ask`, `external`) picks the mapping when `--ams`/`--no-ams` aren't given.

### Config & paths (`src/config.rs`)

- `~/.config/bambuprint/config.json` holds `Settings`: region, device id, slicer path, default printer,
  browser, presets, AMS mode.
- Data lives in `~/.local/share/bambuprint/`: `plugins/`, `bambu-studio/`, and `agent/` (mode 0700, holds the token).

### Interactive setup (`src/setup.rs`, `src/menu.rs`)

`menu::choose` shows numbered options; Enter takes the default. Prompts go to stderr. The setup steps are
plain functions over `&mut Settings`, saved after each step.
`config set KEY` without a value (and `config -i`) reuses those pickers through `setup::edit_key`/`edit_menu`;
`setup::KEYS` lists the keys, so a new setting needs an entry there plus arms in `config_cmd`'s set/unset.

## Testing limits

A real sign-in, printer listing, AMS status and `start_print` can only be checked with a real Bambu account and
printer. To exercise the plugin without one, inject a fake session (`change_user` with dummy JSON) into an
isolated agent dir: `connect_server` should then report `rc=5` (bad credentials), which shows that the network
path works.

## Licensing note

`shim/bambu_abi.hpp` mirrors struct layouts from Bambu Studio (AGPL-3.0). Keep that in mind before
redistributing.
