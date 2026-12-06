#!/bin/sh
# Runs tests/stacks/demo through systemd with casebmc-stack, as CI does:
# root, Docker, the units installed and server.stacks_dir set to tests/stacks.
set -eu

OUT=/tmp/casebmc-ci
rm -rf "$OUT"
mkdir -p "$OUT"
: >"$OUT/hooks"
: >"$OUT/monitor"

fail() {
    echo "FAILED: $*" >&2
    casebmc-stack health >&2 || true
    journalctl --no-pager -n 80 -u 'casebmc-stack@demo.service' -u 'casebmc-stack-monitor@demo.service' >&2 || true
    exit 1
}

# Waits up to $2 seconds for the monitor's state $1.
wait_for() {
    i=0
    while [ "$(casebmc-stack state demo)" != "$1" ]; do
        i=$((i + 1))
        [ "$i" -le $(($2 * 4)) ] || fail "no state $1 after $2 s (now $(casebmc-stack state demo))"
        sleep 0.25
    done
    echo "state: $1"
}

count() { grep -c "^$1\$" "$OUT/monitor" || true; }
containers() { docker ps -aq --filter label=com.docker.compose.project=demo; }

casebmc-stack up demo
systemctl is-active --quiet casebmc-stack@demo.service || fail "the stack's unit is not active"
systemctl is-active --quiet casebmc-stack-monitor@demo.service || fail "the monitor is not active"
grep -q "^pre-start demo demo\$" "$OUT/hooks" || fail "pre-start did not run with STACK"
grep -q "^post-start demo demo\$" "$OUT/hooks" || fail "post-start did not run"
wait_for up 60
[ "$(count ON_DOWN)" = 1 ] || fail "ON_DOWN did not run once at start"
[ "$(count ON_UP)" = 1 ] || fail "ON_UP did not run"
casebmc-stack list | tee /dev/stderr | grep -Eq '^demo +enabled +active +up +app:running' || fail "list"

# A stopped container makes the stack down at once (Docker events).
# shellcheck disable=SC2046 # one ID per word
docker stop $(containers) >/dev/null
wait_for down 10
[ "$(count ON_DOWN)" = 2 ] || fail "ON_DOWN did not run for the stop"
# shellcheck disable=SC2046
docker start $(containers) >/dev/null
wait_for up 60
[ "$(count ON_UP)" = 2 ] || fail "ON_UP did not run again"

casebmc-stack reload demo
grep -q "^reload demo demo\$" "$OUT/hooks" || fail "reload"

# Only the monitor restarts (a package upgrade): handed over up, no ON_DOWN.
systemctl restart casebmc-stack-monitor@demo.service
wait_for up 10
sleep 3
[ "$(casebmc-stack state demo)" = up ] || fail "not up after the monitor's restart"
[ "$(count ON_DOWN)" = 2 ] || fail "ON_DOWN ran at the monitor's restart"
[ "$(count ON_UP)" = 2 ] || fail "ON_UP ran at the monitor's restart"
journalctl --no-pager -u casebmc-stack-monitor@demo.service | grep -q "taken over from the previous monitor" ||
    fail "the new monitor did not take over"

# The stack restarts: its monitor is restarted with it, and ON_DOWN runs.
casebmc-stack restart demo
wait_for up 60
[ "$(count ON_DOWN)" = 4 ] || fail "ON_DOWN did not run at the stack's restart (stop and start)"
[ "$(count ON_UP)" = 3 ] || fail "ON_UP did not run after the stack's restart"

# The monitor stops first and leaves `stopped`; the containers go.
casebmc-stack down demo
wait_for stopped 30
[ "$(count ON_DOWN)" = 5 ] || fail "ON_DOWN did not run at the stop"
[ -z "$(containers)" ] || fail "containers left behind"
grep -q "^post-stop demo demo\$" "$OUT/hooks" || fail "post-stop did not run"
! systemctl is-enabled --quiet casebmc-stack@demo.service || fail "still enabled"

# The daily apt upgrade: off by default, so no state; on, a state casebmc reads.
H=/run/casebmc-server/host-upgrade.json
casebmc-stack __host-refresh
[ ! -e "$H" ] || fail "host-upgrade shown while off"
printf '[host.upgrade]\nenable = true\n' >/etc/casebmc/casebmc.d/60-ci-upgrade.toml
casebmc-stack __host-refresh
grep -q '"label":"upgrade"' "$H" || fail "no host-upgrade state"
casebmc-stack host status | grep -q "daily upgrade: on" || fail "host status"
rm /etc/casebmc/casebmc.d/60-ci-upgrade.toml
casebmc-stack __host-upgrade | grep -q "is off" || fail "the timer's run did not see the switch"
[ ! -e "$H" ] || fail "host-upgrade left after switching off"

echo "casebmc-stack: all good"
