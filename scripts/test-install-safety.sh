#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Offline regression tests for the installer's web-bundle safety helpers.
#
#   scripts/test-install-safety.sh
#
# Sources scripts/install.sh in library mode (OPENMESH_INSTALL_LIB=1) so the guard/swap functions
# can be exercised without downloading a release or touching real install paths.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OPENMESH_INSTALL_LIB=1
export OPENMESH_INSTALL_LIB
# shellcheck disable=SC1091
. "$ROOT/scripts/install.sh"

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}

pass() {
    printf 'ok: %s\n' "$*"
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/openmesh-install-test.XXXXXX")
trap 'rm -rf "$tmp"' 0 1 2 15

# --------------------------------------------------------------------------- unsafe targets
om_data_dir="$tmp/data"
om_config_dir="$tmp/config"
om_bin_dir="$tmp/bin"
om_doc_dir="$tmp/doc"
HOME="$tmp/home"
export HOME
mkdir -p "$HOME" "$om_data_dir" "$tmp/dedicated"

for unsafe in "" "/" "." ".." "relative/web" "$HOME" "$tmp" "$om_data_dir"; do
    if om_web_target_is_unsafe "$unsafe"; then
        pass "refuses unsafe web dir '$unsafe'"
    else
        fail "should refuse web dir '$unsafe'"
    fi
done
for safe in "$tmp/dedicated" "$tmp/dedicated/nested" "/usr/share/openmesh/web"; do
    if om_web_target_is_unsafe "$safe"; then
        fail "should accept dedicated web dir '$safe'"
    else
        pass "accepts dedicated web dir '$safe'"
    fi
done

# --------------------------------------------------------------------------- ownership detection
mkdir -p "$tmp/legacy/assets" && : > "$tmp/legacy/index.html"
om_web_bundle_owned "$tmp/legacy" || fail "legacy SPA bundle should be recognised"
mkdir -p "$tmp/stranger/sub" && : > "$tmp/stranger/sub/file"
if om_web_bundle_owned "$tmp/stranger"; then
    fail "unrelated directory must not be treated as a web bundle"
fi
pass "ownership detection (marker/legacy/unrelated)"

# --------------------------------------------------------------------------- staged swap
om_dry_run=0
om_sudo=""
om_web_root="$tmp/bundle-src"
mkdir -p "$om_web_root/assets"
printf '<html>new panel</html>\n' > "$om_web_root/index.html"
: > "$om_web_root/assets/app.js"

om_web_dir="$tmp/dedicated/web"
om_install_web
[ -f "$om_web_dir/index.html" ] || fail "new bundle missing index.html"
[ -f "$om_web_dir/assets/app.js" ] || fail "new bundle missing asset"
[ -f "$om_web_dir/.openmesh-web-bundle" ] || fail "new bundle marker missing"
grep -q "new panel" "$om_web_dir/index.html" || fail "new bundle content missing"
[ ! -d "$om_web_dir.new-$$" ] || fail "staging directory left behind"
[ ! -d "$om_web_dir.old-$$" ] || fail "backup directory left behind"
pass "fresh staged install writes bundle and marker"

# Upgrade over an existing owned bundle replaces content and keeps unrelated paths untouched.
printf 'stale\n' > "$om_web_dir/stale.txt"
printf '<html>v2</html>\n' > "$om_web_root/index.html"
om_install_web
grep -q "v2" "$om_web_dir/index.html" || fail "upgrade did not install new content"
[ ! -e "$om_web_dir/stale.txt" ] || fail "upgrade left stale file from old bundle"
pass "upgrade replaces an owned bundle atomically"

# Refuse to replace an existing directory that is not ours, even if it is the configured target.
mkdir -p "$tmp/victim/web" && : > "$tmp/victim/web/keep.txt"
om_web_dir="$tmp/victim/web"
if (om_install_web) >/dev/null 2>&1; then
    fail "installer must refuse a non-bundle web directory"
fi
[ -f "$tmp/victim/web/keep.txt" ] || fail "non-bundle directory contents were modified"
pass "refuses to touch unrelated existing directory"

# Uninstall guard: unsafe/foreign paths are left alone (function-level check used by om_uninstall).
if om_web_target_is_unsafe "/"; then
    pass "uninstall guard blocks recursive delete of /"
else
    fail "uninstall guard must block /"
fi

printf 'installer safety tests: PASS\n'
