#!/bin/bash
# Tries what an installer for Windows puts there, and that it takes all of it
# away again. In Git Bash on Windows:
#   tests/installed.sh ./lightcheck-setup.exe target/packages/window-test.exe
# The second is tests/window.rs, ready to run. `make ci.exe` builds both, and
# the Packages workflow runs this on what that built.
set -euo pipefail

# Git Bash would take /S for a path.
export MSYS_NO_PATHCONV=1
setup=$1
window=$2
app=$(cygpath -m "$LOCALAPPDATA")/lightcheck
menu="$(cygpath -m "$APPDATA")/Microsoft/Windows/Start Menu/Programs/lightcheck"

die() {
	echo "$1" >&2
	exit 1
}

# Asks for something again and again for half a minute, until it is so.
soon() {
	local end=$((SECONDS + 30))
	until "$@"; do
		[ $SECONDS -lt $end ] || return
		sleep 0.5
	done
}

# What the installer put somewhere, of all that it does.
there() {
	local found
	for found in "$app" "$menu"; do
		if [ -e "$found" ]; then echo "$found"; fi
	done
	for found in lightcheck Erko-IM\\lightcheck Classes\\lightcheck.picture \
		Classes\\Applications\\lightcheck.exe Microsoft\\Windows\\CurrentVersion\\Uninstall\\lightcheck; do
		if reg query "HKCU\\Software\\$found" >/dev/null 2>&1; then echo "$found"; fi
	done
	for found in RegisteredApplications:lightcheck Classes\\.cr3\\OpenWithProgids:lightcheck.picture; do
		if reg query "HKCU\\Software\\${found%:*}" /v "${found#*:}" >/dev/null 2>&1; then echo "$found"; fi
	done
}
all=9
gone() { [ -z "$(there)" ]; }
closed() { ! kill -0 "$open" 2>/dev/null; }
free() { { echo old >"$app/lightcheck.exe"; } 2>/dev/null; }
held() { ! free; }

gone || die "lightcheck is installed here, and this would remove it"

echo "installing it, and once more over itself while it is open"
"$setup" /S /NS
"$app/lightcheck.exe" &
open=$!
sleep 5
closed && die "it doesn't stay open"
"$setup" /S /NS
soon closed || die "the installer leaves it open"

echo "over a program whose file Windows still holds"
soon free || die "its file stays held"
powershell -NoProfile -Command "\$held = [IO.File]::Open('$app/lightcheck.exe', 'Open', 'Read', 'Read'); Start-Sleep 8; \$held.Close()" &
soon held || die "nothing holds it"
"$setup" /S /NS
[ "$(stat -c %s "$app/lightcheck.exe")" -gt 1000000 ] || die "it leaves the old program there"
[ "$(there | wc -l)" -eq $all ] || die "of $all things there is only: $(there)"
[ -s "$app/LICENSE.txt" ] && [ -s "$app/licences.txt" ] || die "it comes without its licences"
# It would stand in Explorer as what every picture is.
if reg query 'HKCU\Software\Classes\lightcheck.picture' | grep REG_; then die "pictures have one name for all"; fi

echo "its window"
LIGHTCHECK_EXE="$app/lightcheck.exe" "$window" --nocapture
[ -e "$(dirname "$window")/window.png" ] || die "there was no screen to see it on"

echo "how long it takes from its start to a picture, and each step on the way"
for _ in 1 2 3 4 5; do
	timeout 60 "$app/lightcheck.exe" --start testdata/jpeg-420.jpg || echo "it doesn't get there"
done

echo "converting"
made=$(cygpath -m "$(mktemp -d)")
"$app/lightcheck.exe" --convert png --to "$made" testdata/heic-tiles.heic
[ -s "$made/heic-tiles.png" ] || die "it made no file"
rm -r "$made"

echo "removing it, once it was made the app for two formats"
for end in cr3 qoi; do reg add "HKCU\\Software\\Classes\\.$end" /ve /d lightcheck.picture /f >/dev/null; done
reg add 'HKCU\Software\lightcheck\Before' /v .cr3 /d their.app /f >/dev/null
reg add 'HKCU\Software\lightcheck\Before' /v .qoi /d "" /f >/dev/null
"$app/uninstall.exe" /S
soon gone || die "this is left behind: $(there)"
grep -q their.app <<< "$(reg query 'HKCU\Software\Classes\.cr3' /ve)" || die "the app a format had before isn't back"
if grep -q lightcheck <<< "$(reg query 'HKCU\Software\Classes\.qoi' /ve)"; then die "a format is left without an app"; fi
reg delete 'HKCU\Software\Classes\.cr3' /ve /f >/dev/null
