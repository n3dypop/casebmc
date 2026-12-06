# casebmc

casebmc manages the hardware of Raspberry Pi 5 cases the way a BMC manages a
server: case fans with a fail-safe, the front panel OLED, RGB LEDs, the power
button, PiPower 5 / UPS boards, notifications and metrics. It is one small
native daemon (`casebmcd`) and a command-line tool (`casebmc`).

The optional `casebmc-server` package adds what a small home server needs
next to that: Docker Compose stacks started and stopped by systemd, with
hooks and a monitor per stack whose state shows on the case, and an
optional daily apt upgrade
([below](#home-server-docker-compose-stacks)).

It supports the hardware of the SunFounder Pironman 5 family and can replace
the vendor `pironman5` software. casebmc is an independent project, written
from scratch; it is not affiliated with SunFounder.

## Why

- **Fans fail safe.** The fan loop runs on its own thread. If casebmcd stops,
  panics or loses the temperature, the case fans are switched on. When it is
  killed outright (or the watchdog finds the fan loop stuck for 30 s), the
  fan GPIO keeps its last state until systemd restarts casebmcd about two
  seconds later, which first switches the case fans on. With the default
  `fan.gpio_mode = "always_on"` they are never switched off at all.
- **The kernel keeps the Pi 5 fan.** By default the kernel's thermal governor
  and trip points drive it. `fan.pwm_min_level` and `fan.pwm_control =
  "casebmc"` can only add cooling on top: casebmc never turns the fan lower
  than the kernel would.
- **Unprivileged.** casebmcd runs as the `casebmc` user. It needs no sudoers
  entry; powering off goes through logind and polkit, and respects
  inhibitors (backups, upgrades) except when the battery is about to run out.
- **Quiet on the SD card.** Nothing is written to disk by default: logs go to
  journald, history stays in memory, long-term data goes to Prometheus
  (`/metrics`) or an external InfluxDB.
- **Closed by default.** The HTTP API is off; when on, it listens on
  localhost and needs a token. MQTT and NUT are opt-in.
- **Changes apply at once.** `casebmc config set` validates and applies a
  setting without a restart, and keeps it in `/var/lib/casebmc/state.toml`.
- **UPS events you can trust.** Input loss is debounced, low battery is
  reported once per outage, the shutdown threshold is written to the board
  at every start, and a power-failure test always reconnects the input.

## Supported hardware

| Model id   | Case                 | Hardware casebmc drives |
|------------|----------------------|-------------------------|
| `base`     | Pironman 5           | OLED, 4 WS2812 LEDs, Pi 5 fan, GPIO case fans, power key, IR receiver |
| `max`      | Pironman 5 Max       | as base, plus the fan LED |
| `mini`     | Pironman 5 Mini      | WS2812 LEDs, Pi 5 fan, GPIO case fans, fan LED |
| `nas`      | Pironman 5 NAS       | OLED, Pi 5 fan, case button via its MCU |
| `ups`      | Pironman 5 UPS       | OLED (with battery pages), I2C RGB controller, Pi 5 fan, UPS board |
| `pipower5` | PiPower 5            | UPS board |
| `pro_max`  | Pironman 5 Pro Max   | OLED, 18 WS2812 LEDs, fans on the Pi 5 fan path, power key, IR receiver |

The model is detected from the I2C bus. Base, Max and Pro Max look alike
there, so set `model` for a Max or Pro Max. `casebmc model` shows what was
detected.

On the Pironman 5 (base) the case fans light up in changing colours by
themselves whenever they run; nothing controls those lights except switching
the fans off (`fan.gpio_mode`). `rgb.*` sets the four LEDs on the board.

casebmc is used day to day on a Pironman 5 (base). Not every function has
been tried on every case yet. Report problems with the output of
`casebmc doctor`.

## Install

casebmc targets Raspberry Pi OS (Bookworm or later), Debian and Ubuntu on a
Raspberry Pi 5.

Each [release](https://github.com/n3dypop/casebmc/releases) carries the
arm64 packages (`casebmc`, and `casebmc-server` for Docker Compose stacks),
`casebmc-update` and `SHA256SUMS`. Download the script, read
it, and let it install the newest release (it checks the SHA-256 sum and the
package fields before `apt install`):

```sh
curl -fsSLO https://github.com/n3dypop/casebmc/releases/latest/download/casebmc-update
less casebmc-update
sudo sh casebmc-update
```

The package installs the script as `/usr/bin/casebmc-update` for later
updates; `/etc/casebmc/casebmc.toml` is kept as it is:

```sh
casebmc-update --check           # exit 10 when a newer release exists
sudo casebmc-update              # install it
sudo casebmc-update --version 0.1.0   # a given release, also an older one
sudo casebmc-update --server     # also install casebmc-server
```

Once casebmc-server is installed, `casebmc-update` updates both packages
together.

Each package also has a build provenance attestation:
`gh attestation verify casebmc_*_arm64.deb --repo n3dypop/casebmc` (the same
for `casebmc-server_*_arm64.deb`).

Or build the package yourself (on the Pi, or any arm64 Linux):

```sh
cargo install cargo-deb
cargo deb
cargo deb --variant server   # casebmc-server, if wanted
sudo apt install ./target/debian/casebmc_*_arm64.deb
```

Then:

```sh
casebmc bootcfg check          # lines the model needs in config.txt
sudo casebmc bootcfg apply     # add them (backup kept), then reboot
casebmc doctor                 # devices, permissions, leftovers
casebmc status
```

Add yourself to the `casebmc` group to use `casebmc` without sudo. The group
controls the daemon, including shutdown and reboot, and can read
`/etc/casebmc/casebmc.toml`.

### Power key

casebmcd reads the Pi 5 power key without taking it from logind. To let a
short press change the OLED page instead of powering off, install the
example drop-in:

```sh
sudo install -Dm644 /usr/share/casebmc/examples/50-casebmc-powerkey.conf /etc/systemd/logind.conf.d/
```

With it, a long hold still powers off through logind even when casebmcd is
not running. `button.grab = true` takes the key away from logind instead.

## Configuration

`/etc/casebmc/casebmc.toml` lists every setting with its default, commented
out. Layers, lowest first (later ones win):

1. built-in defaults, then the model's defaults;
2. drop-ins of other packages, `/usr/lib/casebmc/casebmc.d/*.toml`;
3. `/etc/casebmc/casebmc.toml`;
4. your drop-ins, `/etc/casebmc/casebmc.d/*.toml`, for settings you keep
   elsewhere (a configuration repository, a package of your own). A file here
   with the name of a package drop-in hides that one;
5. runtime changes (`casebmc config set`), kept in `/var/lib/casebmc/state.toml`.

Drop-ins are read in name order (`50-site.toml`); names starting with `.` and
names not ending in `.toml` are skipped. Tables merge key by key; any other
value, lists included, replaces the one below. `casebmc config get KEY
--origin` shows which files set a key, and `casebmc doctor` lists the
drop-ins and any runtime values that override the files.

```sh
casebmc config get fan
casebmc config get oled.pages --origin
casebmc config set fan.gpio_mode quiet
casebmc config set oled.pages '["mix", "disk", "clock"]'
casebmc config unset fan.gpio_mode
casebmc config set fan.pwm_min_level 1   # keep the Pi 5 fan at least on low
casebmc config check          # validate the files without the daemon
sudo systemctl reload casebmcd
```

Secrets (SMTP and MQTT passwords, the API token, the InfluxDB token) live in
their own files, mode 0640, owner root, group casebmc, or come from systemd
credentials (`LoadCredential=`). Members of the casebmc group can read such
files; to keep a secret from them, make the file `0600 root:root` and pass it
with `LoadCredential=` in a drop-in for `casebmcd.service`. Secret files and
the places secrets are sent to can only be changed in the config file, not
with `casebmc config set` or the HTTP API.

### Events and actions

Button gestures, the vibration sensor, UPS conditions, alerts and watched
services are events;
`[events]` maps them to actions:

```toml
[events]
"button.click" = "oled_wake_next"
"button.double_click" = "oled_prev"
"button.long_press" = "oled_show_shutdown"
"button.long_press_released" = "shutdown"
"ups.critical_battery" = "shutdown_critical"
```

Actions: `none`, `oled_wake`, `oled_wake_next`, `oled_next`, `oled_prev`,
`oled_show_shutdown`, `oled_off`, `oled_toggle`, `oled_show_services`,
`rgb_toggle`, `shutdown`, `shutdown_critical`, `reboot`. `casebmc action <name>` runs one by hand.

### Custom OLED pages

Pages of your own go in `[oled.custom.NAME]` as a list of items drawn in
order on the 128x64 frame (x right, y down, from the top left). List the
name in `oled.pages` to show it.

```toml
[oled]
pages = ["home", "mix", "clock"]

[oled.custom.home]
items = [
  { kind = "text", x = 64, y = 0, text = "{hostname}", font = "medium", align = "center" },
  { kind = "icon", x = 0, y = 18, name = "cpu" },
  { kind = "bar", x = 14, y = 18, w = 80, h = 10, value = "system.cpu_percent" },
  { kind = "text", x = 127, y = 19, text = "{temp:temp}", align = "right" },
  { kind = "text", x = 0, y = 34, text = "{ip}  {system.net.eth0.rx_bps:bps}" },
  { kind = "text", x = 0, y = 54, text = "{user.note}{ups.on_battery:? ON BATTERY}", font = "tiny" },
]
```

| Item | Fields |
|---|---|
| `text` | `x`, `y`, `text`; `font` tiny (4x6), small (6x10, default), medium (7x13 bold), large (10x20); `align` left, center, right |
| `bar` | `x`, `y`, `w`, `h`, `value` (a variable), `min` (0), `max` (100) |
| `icon` | `x`, `y`, `name`: lan, wifi, cpu, ram, temp, fan, disk, sd, usb, plug, bolt, battery, charging |
| `line` | `x1`, `y1`, `x2`, `y2` |
| `rect` | `x`, `y`, `w`, `h`, `fill` (false) |
| `image` | `x`, `y`, `file`: a PBM (P1 or P4, at most 128x64) in /etc/casebmc/oled/; black pixels light up |

Text is a template: `{name}` or `{name:format}`, `{{` and `}}` for braces; an
unknown name shows `--`. Formats: `.N` (N decimals), `int`, `pct`, `temp`
(°C in, the configured unit out), `bytes`, `bps`, `dur` (seconds), `upper`,
`?TEXT` (TEXT when the value is set and not 0/false), `!TEXT` (the reverse).

`casebmc oled vars [filter]` lists the variables with their values: every
reading under `system.`, `fan.` and `ups.` (lists by index and by name, such
as `system.disks.nvme0n1.percent`), plus `hostname`, `time`, `time_s`,
`date`, `weekday`, `ip`, `temp`, `temp_unit`, `blink`. Scripts can add
`user.NAME` values with `casebmc oled var set NAME VALUE` (kept in memory
until the daemon restarts). `casebmc oled preview NAME` draws any page as
text without changing the display; `casebmc config check` reports mistakes.

### Services watched by other programs

casebmc can show the state of services that other programs watch, such as
containers or system units: a health checker writes one small JSON file per
service, and casebmc reads them. casebmc never checks a service itself.

```sh
casebmc config set services.dirs '["/run/my-monitor"]'
casebmc config set oled.pages '["mix", "services", "disk"]'
```

Each file is `<dir>/<name>.json`, where the name is 1-32 of a-z, 0-9, `_`
and `-`:

```json
{ "state": "up", "checked": 1767225600, "since": 1767220000, "label": "dns", "detail": "2 containers running" }
```

| Field | |
|---|---|
| `state` | required: `up`, `down`, `starting`, `stopping`, or `stopped` (stopped on purpose: no alarm, never stale) |
| `checked` | Unix time of the last check (default: the file's modification time) |
| `since` | Unix time the state began |
| `label` | name on the OLED (default: the file name; at most 32 characters, Latin-1 shows best) |
| `detail` | a short explanation (at most 128 characters) |
| `stale_after` | seconds after `checked` before the service goes stale, for writers that report less often than `services.stale_after` (at most a week) |

Other fields are ignored. Write a temporary file in the same directory and
rename it over the old one, so casebmc never reads half a file; names that
start with `.` are skipped. Delete the file to remove the service. A service
whose `checked` time is older than `services.stale_after` seconds (60), or
whose file cannot be read (symbolic links and anything but a regular file
are not read) or has no valid `state`, shows as `unknown`.
Directories are read every `services.interval` seconds (5), and must be
readable by the `casebmc` user. At most 32 services are shown.

What casebmc does with them:

- the `services` OLED page: `x/y UP` (`stopped` ones not counted), then one
  row per service, problems (down, unknown) first and drawn inverted; with
  more than five, the screens turn every `oled.scroll_interval` seconds;
- the events `service_down` (a service became down or unknown, also when
  first seen so) and `service_up` (one of those is up again). The model
  defaults map `service_down` to `oled_show_services`, which wakes the display
  on the `services` page (or only wakes it when the page is not listed). Both
  can be notified (`notify.events`), and are not by default;
- `services.*` variables for custom pages (`services.up`,
  `services.problems`, `services.list.NAME.state`, ...), `services` in the
  status API and `casebmc status`, `casebmc_service_state` and
  `casebmc_services_problems` in `/metrics`, and `service_NAME` in the MQTT
  state.

## Home server: Docker Compose stacks

The `casebmc-server` package (`sudo casebmc-update --server`; it needs
Docker's `docker-compose-plugin`) runs Docker Compose stacks as systemd
units, each with a monitor whose state casebmc shows like any watched
service. casebmcd itself stays unprivileged and never talks to Docker: the
stacks and their monitors run as root in their own units, and casebmcd
only reads the state files they write.

A stack is a directory `<server.stacks_dir>/<name>/` (default `/srv/stacks`;
the name is 1-32 of a-z, 0-9, `_` and `-`) holding `compose.yaml` and
optionally:

| File | |
|---|---|
| `hooks/pre-start`, `post-start` | run before and after the containers start; a failing `pre-start` stops the start |
| `hooks/pre-stop`, `post-stop` | run around stopping; a failure does not keep the containers running |
| `hooks/reload` | run by `casebmc stack reload`: re-read settings without stopping |
| `monitor.conf` | how the monitor checks the stack, and what it runs on changes |

Hooks and monitor commands run with `sh`, as root, in the stack's
directory, with `STACK` and `STACK_DIR` (also `CASEBMC_STACK` and
`CASEBMC_STACK_DIR`) set.

```sh
casebmc stack list               # every stack: enabled, active, monitor, containers
sudo casebmc stack up dns        # start now and at every boot
sudo casebmc stack down dns      # stop, and no longer at boot
sudo casebmc stack restart dns   # after changing an image version, say
casebmc stack health             # the monitors' states
casebmc stack logs dns -f        # docker compose logs
```

`casebmc stack` runs `/usr/sbin/casebmc-stack`; `up`, `down`, `restart` and
`reload` use sudo when not run as root. `casebmc-stack@<name>.service`
starts a stack after Docker and the network, and stops it before them at
shutdown; `docker compose up --wait` waits up to 180 s for the containers to
be running and healthy. To order stacks after another service too (a VPN,
say), add a drop-in such as
`/etc/systemd/system/casebmc-stack@.service.d/10-after.conf`:

```ini
[Unit]
After=tailscaled.service
```

The stack's unit starts `casebmc-stack-monitor@<name>.service`, which stops
first, so its `ON_DOWN` runs while the stack and the network are still up.
The monitor:

- counts the stack as down at start and runs `ON_DOWN` (until it succeeds),
  so the safe side holds until checks say otherwise; it reports `starting`
  meanwhile;
- makes it `up` after `UP_AFTER` passing checks in a row and runs `ON_UP`;
  `down` after `DOWN_AFTER` failing ones and runs `ON_DOWN` (tried again at
  the next check if it fails);
- makes it `down` at once when Docker reports a container of the stack
  killed, stopped, dead, out of memory or paused;
- runs `ON_DOWN` when it ends, and leaves `stopped` when the stack was
  stopped (or the host shuts down), `down` when the monitor or the stack
  failed;
- except when only the monitor restarts (`systemctl restart` of its unit, or
  a package upgrade) while the stack keeps running and is `up`: then the old
  monitor hands over without `ON_DOWN`, and the new one, if it starts within
  2 minutes, begins `up` without the `ON_DOWN` at start.

`monitor.conf`, `KEY=value` lines (`#` starts a comment):

| Key | Default | |
|---|---|---|
| `CHECK` | every container running, and healthy if it has a health check | a command; exit status 0 means healthy. With the default, a health check still `starting` counts neither way (after a start, or Docker restarting) |
| `ON_UP`, `ON_DOWN` | nothing | commands run when the state changes (at most 90 s) |
| `INTERVAL` | 10 | seconds between checks (a `CHECK` gets at most 30 s) |
| `UP_AFTER`, `DOWN_AFTER` | 3, 2 | checks in a row |
| `RESTART_AFTER` | 0 (never) | restart the stack after this many failing checks in a row |

States go to `<server.state_dir>/<name>.json` (default
`/run/casebmc-server`), which the package's drop-in
`/usr/lib/casebmc/casebmc.d/20-server.toml` adds to `services.dirs` with
`services.stale_after = 120`. Put `server.stacks_dir` in a drop-in of your
own, such as `/etc/casebmc/casebmc.d/50-site.toml`: unlike
`/etc/casebmc/casebmc.toml`, drop-ins are readable by every user, so
`casebmc stack list` finds the stacks without root.

### Daily apt upgrade

casebmc-server can also keep the host's apt packages up to date. It is off
until switched on, best in a drop-in:

```toml
[host.upgrade]
enable = true
```

`casebmc-host-upgrade.timer` then runs every day at about 04:00 (another
time: `systemctl edit casebmc-host-upgrade.timer`, missed runs happen after
the next boot): `apt-get update`, then `apt-get upgrade --with-new-pkgs`,
keeping configuration files you changed. Upgrades that would remove packages
are held back for `apt full-upgrade` by hand, and nothing reboots. The log is
`journalctl -u casebmc-host-upgrade`.

The result shows as the watched service `host-upgrade` (labelled `upgrade`
on the OLED), renewed every 30 minutes and after each run:

| State | When |
|---|---|
| `up` | the last upgrade worked; the detail names packages held back, if any |
| `down` | the last upgrade failed, a reboot is needed (`/run/reboot-required`, from any upgrade), or none worked for three days |
| `starting` | no upgrade has run yet |

```sh
casebmc stack host status        # last upgrade, held back, reboot needed
sudo casebmc stack host upgrade  # upgrade now (also when the daily one is off)
```

## Command line

| Command | Does |
|---|---|
| `casebmc status` | readings, fan, UPS, display, watched services |
| `casebmc events` / `casebmc history --csv` | recent events / in-memory history |
| `casebmc log [-f] [-l warn] [-g fan]` | casebmcd's log from the journal |
| `casebmc oled show` / `oled preview PAGE` | the current display / any page as text |
| `casebmc oled vars` / `oled var set NAME VALUE` | variables for custom pages / set a `user.` one |
| `casebmc ups status` / `ups buzz low_battery` / `ups test 60` | UPS readings, buzzer, power-failure test |
| `casebmc notify test` | test message through every enabled channel |
| `casebmc doctor` | checks with suggested fixes |
| `casebmc bootcfg check\|apply\|remove` | config.txt lines for the model |
| `casebmc kiosk enable` | full-screen status page on an attached display |
| `casebmc pironman5 migrate` / `purge` | move from pironman5 |
| `casebmc stack list\|up\|down\|logs NAME` | Docker Compose stacks (casebmc-server) |
| `casebmc stack host status` / `host upgrade` | the daily apt upgrade (casebmc-server) |

Add `--json` for machine-readable output.

## Interfaces

- **Prometheus**: `GET /metrics` (`casebmc_*` metrics) when `http.enable`.
- **HTTP API**: `GET /api/v1/status|events|history|config`,
  `POST /api/v1/request` with the same JSON requests as the socket. Needs
  `Authorization: Bearer <token>`, except status and history while
  `http.status_page` is on; changes also need `http.allow_control` (off by
  default). Sockets, secret files and where secrets are sent (mail server,
  webhook, MQTT, InfluxDB) can only be changed in the config file.
- **Status page**: `GET /`: readings, history charts with CSV download and,
  with the token and `http.allow_control`, settings and actions (reboot,
  shutdown, LEDs, display). Also used by `casebmc kiosk`.
- **MQTT**: state JSON and Home Assistant discovery (publish only).
- **NUT**: a read-only subset of the upsd protocol, so `upsmon` on this or
  other machines can shut down with the UPS (`[nut]`).
- **Notifications**: e-mail (TLS verified, timeouts, rate limited) and
  webhooks, with the temperature, fan and battery readings.

## Moving from pironman5

1. Import the settings (prints TOML; `--write` saves it, keeping the replaced
   file as `.bak`; the commented reference stays in
   `/usr/share/casebmc/examples/casebmc.toml`):

   ```sh
   sudo casebmc pironman5 migrate --write /etc/casebmc/casebmc.toml --force
   ```

2. Stop pironman5 and see what it left behind (changes nothing):

   ```sh
   sudo systemctl disable --now pironman5
   sudo casebmc pironman5 purge
   ```

3. Remove it. Every configuration file that is edited is copied to
   `/var/backups/pironman5-purge-<time>/` first:

   ```sh
   sudo casebmc pironman5 purge --apply
   ```

   Kept unless asked for: the PiPower 5 driver (`--pipower5`), InfluxDB
   (`--influxdb drop-db|purge`), pi-hdmi-edid (`--hdmi-edid`), the i2c-dev
   line (`--i2c-dev`, only duplicates are removed otherwise), the Debian
   trixie apt source the installer added (`--trixie-source`), lgpio built
   from source (`--lgpio-source`), the autologin change (`--autologin`), the
   apt packages the installer added (`--apt-packages`; only those nothing else
   needs). `--all` selects all of them except `--i2c-dev`, because casebmc uses
   `/dev/i2c-1` too.

4. Add casebmc's boot lines, reboot, and run `casebmc doctor`:

   ```sh
   sudo casebmc bootcfg apply && sudo reboot
   ```

| pironman5 | casebmc |
|---|---|
| `pironman5 -c` | `casebmc config get` |
| `pironman5 -gm 3` | `casebmc config set fan.gpio_mode balanced` |
| `pironman5 -rs rainbow` | `casebmc config set rgb.style rainbow` |
| `pironman5 -op mix,disk` | `casebmc config set oled.pages '["mix","disk"]'` |
| `pironman5 variant` | `casebmc model` |
| `pironman5 doctor` | `casebmc doctor` |
| `pironman5 launch-browser -a on` | `casebmc kiosk enable` |
| `pironman5 uninstall` | `casebmc pironman5 purge --apply` |
| dashboard history | Prometheus / InfluxDB push / `casebmc history` |

## Development

```sh
cargo test
cargo run --bin casebmcd -- --simulate --config ./dev.toml --state ./state.toml --socket /tmp/casebmc.sock
cargo run --bin casebmc -- --socket /tmp/casebmc.sock status
```

`--simulate` needs no hardware: temperature and UPS are simulated and
nothing is powered off.

Releases: set `version` in Cargo.toml and push the tag `v` + that version
(`v0.2.0`, or `v0.2.0-rc.1` for a pre-release). The release workflow runs
every CI check on the tagged commit, builds the package on Debian 12 arm64
(so it installs on Bookworm and later) and publishes it with `SHA256SUMS` and
`casebmc-update`. Actions are pinned to commits and the Rust and cargo-deb
versions are set in the workflows.

## License

MIT. See [LICENSE](LICENSE).
