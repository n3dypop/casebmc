# Changelog

## 0.9.0 (2026-12-07)

### Added

- `casebmc secret` lists the secrets (API token, SMTP, MQTT and InfluxDB)
  and where they are kept; `sudo casebmc secret NAME` asks for one without
  showing it (or reads it from standard input) and writes the file the
  configuration names, 0640 root:casebmc; `--remove` deletes it.

### Fixed

- The runtime state file (`/var/lib/casebmc/state.toml`) can no longer set
  what only the config files may set (secret files, where secrets go, the
  socket and the paths the daemon reads); such keys there are ignored with a
  warning.
- serde_json 1.0.157 (RUSTSEC-2026-0649; casebmc does not use the affected
  `RawValue` path). CI checks advisories and licences with cargo-deny.

## 0.8.0 (2026-12-07)

### Changed

- casebmcd asks logind over D-Bus to power off or reboot instead of running
  `systemctl`; a shutdown inhibitor that blocks still refuses the request
  unless the battery is about to run out.
- `casebmc bootcfg apply` installs the `.dtbo` the package ships and no
  longer runs `dtc`; a self-built package needs the overlays compiled before
  `cargo deb` (overlays compiled by older versions are still used).

## 0.7.0 (2026-12-06)

### Added

- A watched service's file may carry a `values` object (numbers, short text,
  true or false); custom OLED pages show them as
  `services.list.NAME.values.KEY` while the report is fresh. Service files
  may be up to 8 KiB.
- `scripts/site-push` copies a case's own settings and images (`site/`,
  ignored by git) to the Pi, checks them and reloads casebmcd.
- `--vendor-dir` for `casebmcd` and `casebmc`, so a development run does not
  read the installed package's drop-ins.
- `casebmc config unset` and `casebmc config reload` say when a change needs
  a restart, as `config set` does.
- The package ships the compiled device tree overlays; `dtc` is only needed
  for self-built packages (`device-tree-compiler` is no longer recommended).
- Purging the package says what it leaves behind (`/etc/casebmc/casebmc.d`,
  `/etc/casebmc/oled`, the casebmc user and group).

### Changed

- Custom page variables for services are by name only
  (`services.list.NAME.*`); a service named with digits no longer collides
  with an index.
- `services.dirs` and `hardware.spi_device` can only be set in the config
  files, like the socket and secret paths.
- More settings are checked: `rgb.spi_hz` (2000000-3200000),
  `ups.i2c_address` (0x03-0x77), `vibration.debounce_ms` (0-1000),
  `notify.webhook.timeout_secs` (1-120), `mqtt.interval` and
  `influxdb.interval` (1-3600). Unknown `rgb.style`, OLED `font` or `align`
  and action names are reported with the key they are in.
- `config get` shows actions by their own name (`oled_wake_next` for the
  upstream `oled_wake_page_next`); the files keep what was written.
- `button.grab`, `button.device_name`, `oled.address`, `rgb.spi_hz` and the
  `model`, `hardware`, `http` and `nut` tables are reported as needing a
  restart.
- `casebmc pironman5 migrate --write` checks the converted settings and
  writes nothing when casebmcd would not accept them.
- `scripts/site-install` copies images before checking, puts everything back
  when the check fails, and removes old images only after a successful
  reload.
- A wrong method on `/status.js` or `/api/v1/oled` gives 405.
- Less work at steady state: RGB styles wake only as often as they change,
  sensors read addresses, interface data, CPU frequency limits and pressure
  at the slow cadence, the UPS reads its constant registers once a minute,
  the fan writes only changes, OLED templates are parsed once per
  configuration, and MQTT, NUT and HTTP wait without polling.

### Fixed

- The control socket and the NUT server closed long-lived connections after
  1 MiB in all; the limit is now per request line.
- When the configuration files could not be read at start, a later
  `config set` replaced the saved runtime settings. They are now read on
  their own, and not overwritten when they cannot be read.
- Notifications stopped for good after the notifier thread restarted.
- A failed notification held back the next try for `notify.min_interval`,
  and `shutdown` was rate-limited.
- `low_battery` fired only once per boot on a weak supply; it warns again
  after the battery recovers.
- A busy fan GPIO line or a missing UPS board logged every second (every
  30 s); each is now logged once, retried every 30 s, and the UPS is
  reopened after repeated read errors.
- The watchdog measured the fan heartbeat with the wall clock.
- Lowering `rgb.led_count` at runtime left the dropped LEDs lit.
- Settings files from casebmc 0.5 and older with `server` or `host` tables
  are still accepted (the tables are ignored).
