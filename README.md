# bambuprint

Slice models and print them on Bambu Lab printers through Bambu Cloud, from the command line.

Cloud access goes through Bambu's own network plugin (`libbambu_networking.so`, the library Bambu Studio
downloads on first start). Slicing goes through Bambu Studio's headless CLI.

## Setup

```sh
cargo install --path .
bambuprint setup
```

`setup` asks numbered questions ("enter a number"). Pressing Enter keeps the default. It covers:

1. Region (global or China cloud)
2. Network plugin: installed automatically if missing
3. Bambu Studio: download the latest AppImage (unpacked to `~/.local/share/bambuprint/bambu-studio`),
   use an existing install, or skip
4. Sign-in: opens **Firefox** on Bambu's sign-in page, so Google, Apple and email accounts all work.
   You can sign in with email and password in the terminal instead.
5. Default printer, picked from the printers on your account
6. AMS behaviour: automatic material/colour matching, ask each time, or always the external spool
7. Settings for slicing plain models: nozzle, print quality, and filament (offered from what's loaded in the AMS)

Each step also has its own command: `bambuprint login` (browser; `--password` for the terminal,
`--browser CMD` or `config set browser CMD` for another browser), `bambuprint slicer install`,
`bambuprint plugin install`, and `bambuprint config set ...`.

### Changing settings later

```sh
bambuprint config                     # show every setting and where files live
bambuprint config -i                  # menu of settings: pick one, change it, repeat until Done
bambuprint config set filament        # no value: choose from a numbered list (or a prompt)
bambuprint config set filament "Bambu PETG Basic @BBL A1"   # with a value: set it directly
bambuprint config unset filament      # back to the default
```

`config set KEY` asks with the same menus as `setup`. `config set` with no key, `config set -i` and
`config -i` all open the settings menu. The keys are:

| Key | Value given directly | Asked interactively as |
|---|---|---|
| `region` | `global` or `china` | numbered list |
| `slicer` | path to `bambu-studio` or its AppImage | list: keep, download the latest, use a found install, or enter a path |
| `default-printer` (alias `printer`) | printer name, name prefix or serial | list of the printers on your account (needs sign-in) |
| `browser` | browser command for sign-in, default `firefox` | prompt |
| `ams-mode` (alias `ams`) | `auto`, `ask` or `external` | numbered list |
| `machine` | machine preset, e.g. `"Bambu Lab A1 0.4 nozzle"` | printer model, then nozzle. If the saved process or filament doesn't fit the new printer, you're asked for those too. |
| `plate` (aliases `plate-type`, `bed-type`) | `textured`, `cool`, `eng`, `hot` or `supertack` | numbered list |
| `process` | process preset, e.g. `"0.20mm Standard @BBL A1"` | list of presets made for the saved machine |
| `filament` (alias `filaments`) | filament preset(s), comma-separated, one per colour | material, then filament. Repeat for multi-colour models, or read what's loaded in the default printer's AMS. |

`machine`, `process` and `filament` apply to plain models (STL, STEP, OBJ). `.3mf` projects keep their own
settings unless you pass `--machine`, `--process` or `--filament`. Slice with the filament that's actually
loaded: the preset sets nozzle and bed temperatures, cooling and maximum flow.

### How browser sign-in works

bambuprint listens on `http://localhost:13618`, the same port Bambu Studio uses. It then opens
`bambulab.com/sign-in` in the mode Bambu Studio uses for its "sign in with browser" button. After you
sign in, Bambu's page sends the session back to localhost. bambuprint hands it to the network plugin and
then sends the browser on to Bambu's "signed in" page. Close Bambu Studio first if it's running, because it
uses the same port.

### Slicer presets

Bambu Studio's CLI only resolves *flattened* system presets (`machine_full/`, `process_full/`,
`filament_full/`). Bambu generates these on its servers and doesn't ship them. Raw presets slice with
generic defaults instead (a 200 mm bed and placeholder start G-code), so bambuprint flattens the bundled
presets itself when it installs Studio. It resolves `inherits` and `include` the way Studio does.
`--machine`/`--process`/`--filament` take either a preset name (for example
`"Bambu Lab P1S 0.4 nozzle"`) or a JSON file.

The build plate is a slicing setting: it sets the bed temperature in the G-code. Plain models use the plate
saved by `setup` or `config set plate`. If none is saved, they use the plate the printer model ships with
(Studio's CLI would otherwise pick the Cool Plate). `--plate-type` overrides either default, and `.3mf`
projects keep their own plate unless `--plate-type` is given.

## Usage

```sh
# Print an already-sliced file (File > Export > Export plate sliced file in Bambu Studio)
bambuprint print part.gcode.3mf

# Slice a project (its embedded presets are used) and print plate 2
bambuprint print project.3mf --plate 2

# Slice an STL with the presets chosen in setup, then print
bambuprint print cube.stl

# ...or with other presets for this one job
bambuprint print cube.stl --process "0.12mm Fine @BBL X1C" --filament "Bambu PETG HF @BBL X1C"

# Slice for a different build plate this once (textured, cool, eng, hot, supertack)
bambuprint print cube.stl --plate-type cool

# Change the plate plain models are sliced for (setup asks too)
bambuprint config set plate textured

# Only slice
bambuprint slice project.3mf -o out.gcode.3mf

# Live status: state, progress, temperatures and the AMS slot numbers
bambuprint status
```

### Filament mapping

By default, `print` reads the printer's AMS over MQTT. Each filament on the plate goes to a loaded tray
of the same material, choosing the closest colour. If colours are equally close, a tray with the
same filament ID (`tray_info_idx`) as the slice wins the tie. With `ams-mode` set to `ask` (in setup, or
`config set ams-mode ask`), it shows a numbered list of trays for each filament instead. To override
this for one print:

- `--ams 0,2`: slots in the plate's filament order. A slot is AMS unit × 4 + tray (0–15), 128+ for AMS HT,
  or `ext` for the external spool.
- `--ams 1:0,3:ext`: explicit `filament:slot` pairs.
- `--no-ams`: everything from the external spool.

Use `--dry-run` to see the plate, bed type and mapping without sending anything.

## How it works

`shim/shim.cpp` loads the plugin with `dlopen`. The plugin's exported functions take `std::string`,
`std::function` and structs by value, so they can only be called from C++ built with the same libstdc++ ABI.
The shim exposes a plain C API to Rust and turns every plugin callback into an event on a queue
(`bp_poll_event`). As a result, no Rust code runs on plugin threads.

`shim/bambu_abi.hpp` must match the plugin's ABI exactly. It targets plugin **02.09.02.50**. The CLI
refuses to load a plugin from a different release line, and `plugin install` fetches the matching build.
When Bambu changes the ABI, update that header (from Bambu Studio's `bambu_networking.hpp` /
`NetworkAgent.hpp`) together with `BAMBU_PLUGIN_ABI_VERSION`.

Files:

- `~/.config/bambuprint/config.json`: settings
- `~/.local/share/bambuprint/plugins/`: the plugin
- `~/.local/share/bambuprint/bambu-studio/`: the unpacked Bambu Studio (slicing only) and its flattened presets
- `~/.local/share/bambuprint/agent/`: the plugin's session (holds your token, mode 0700) and logs

Set `BAMBUPRINT_DEBUG=1` to print every event the plugin emits.
