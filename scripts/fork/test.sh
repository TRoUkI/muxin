#!/bin/sh
# Tests muxin-update and muxin-release, on Linux, in a few seconds:
#   scripts/fork/test.sh [update | mac | release | first]
# They run against folders instead of GitHub, in a home of their own. Muxin's
# own packaging and install scripts are the real ones; what's faked is the
# compiler, ssh, gh and the Mac's tools (so real signing isn't tested here).
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
base=$(mktemp -d)
trap 'rm -rf "${base:?}"' EXIT
real_path=$PATH
count=0
t=$base

fail() { echo "FAILED: $*" >&2; [ ! -f "$t/out" ] || sed 's/^/    /' "$t/out" >&2; exit 1; }
ok() { count=$((count + 1)); echo "ok   $*"; }
# Runs a command, its output in $t/out: `works` wants success, `refuses` a failure that says <text>.
works() { "$@" >"$t/out" 2>&1 </dev/null || fail "should work: $*"; }
refuses() { text=$1; shift; if "$@" >"$t/out" 2>&1 </dev/null; then fail "should refuse: $*"; fi; grep -Fq -- "$text" "$t/out" || fail "should say \"$text\": $*"; }
is() { [ "$1" = "$2" ] || fail "$3: got \"$1\", not \"$2\""; }

# A stand-in for the app: knows its version, runs while ~/running is there,
# and doesn't quit while ~/stuck is.
fake_muxin() { # <file> <version>
    cat > "$1" <<APP
#!/bin/sh
case "\${1:-}" in
    --version) echo "muxin $2" ;;
    quit)
        if [ -e "\$HOME/stuck" ]; then echo "error: Muxin didn't answer." >&2; exit 1; fi
        if [ -e "\$HOME/running" ]; then rm "\$HOME/running"; echo "Muxin is quitting."; else echo "Muxin isn't running."; fi ;;
esac
APP
    chmod +x "$1"
}

sums() { (cd "$1" && sha256sum Muxin-* muxin-update > SHA256SUMS.txt); }

# A release on the pretend GitHub. The app inside can say another version than the file's name.
release() { # <owner/repo> <tag> <version> [<version inside>]
    dir=$t/web/$1/releases/download/$2
    s=$(mktemp -d "$t/stage.XXXX")
    mkdir -p "$dir" "$s/Muxin/agents" "$s/Muxin.app/Contents/MacOS"
    fake_muxin "$s/Muxin/muxin" "${4:-$3}"
    cp "$s/Muxin/muxin" "$s/Muxin.app/Contents/MacOS/muxin"
    echo "agent of $3" > "$s/Muxin/agents/muxen-agent-linux-x86_64"
    cp "$root/assets/linux/muxin.desktop" "$root/assets/linux/install.sh" "$s/Muxin/"
    echo png > "$s/Muxin/muxin.png"
    tar -czf "$dir/Muxin-$3-linux-x86_64.tar.gz" -C "$s" Muxin
    tar -cf "$dir/Muxin-$3-macos-arm64.zip" -C "$s" Muxin.app
    cp "$root/scripts/fork/muxin-update" "$dir/muxin-update"
    sums "$dir"
    latest "$1" "$2"
}
latest() { mkdir -p "$t/api/$1/releases"; echo "{\"url\":\"https://x/1\",\"tag_name\": \"$2\",\"name\":\"Muxin\"}" > "$t/api/$1/releases/latest"; }

# Each part in a new folder.
new_home() {
    t=$(mktemp -d "$base/part.XXXX")
    mkdir -p "$t/home/.local/bin" "$t/apps" "$t/brews"
    export HOME="$t/home" MUXIN_UPDATE_API="file://$t/api" MUXIN_UPDATE_WEB="file://$t/web" MUXIN_UPDATE_APPS="$t/apps" MUXIN_UPDATE_BREWS="$t/brews"
    unset XDG_DATA_HOME XDG_CONFIG_HOME DISPLAY WAYLAND_DISPLAY
    cp "$root/scripts/fork/muxin-update" "$HOME/.local/bin/muxin-update"
    update=$HOME/.local/bin/muxin-update
    kept=$HOME/.local/share/muxin-fork
}
version() { "$program" --version | awk '{ print $2 }'; }

# What both systems do the same.
common() {
    release TRoUkI/muxin 0.20.4-fork.1 0.20.4-fork.1
    works "$update"; is "$(version)" 0.20.4-fork.1 "first install"
    is "$(readlink "$HOME/.local/bin/muxin")" "$program" "the muxin command"
    ok "$1: installs where there was none"

    works "$update"; grep -q "already installed" "$t/out" || fail "the same version again"
    refuses "no earlier version" "$update" --back
    ok "$1: nothing to do, nothing to go back to"

    release TRoUkI/muxin 0.20.4-fork.2 0.20.4-fork.2
    mkdir -p "$HOME/.muxen/sessions/a"; echo '{}' > "$HOME/.muxen/sessions/a/session.json"
    touch "$HOME/running"
    works "$update" --check; is "$(version)" 0.20.4-fork.1 "--check changes nothing"
    works "$update"; is "$(version)" 0.20.4-fork.2 "update"
    [ ! -e "$HOME/running" ] || fail "the app wasn't asked to quit"
    [ -f "$HOME/.muxen/sessions/a/session.json" ] || fail "sessions touched"
    ok "$1: updates, the app quits first, sessions stay"

    mv "$t/web" "$t/web.off"
    works "$update" --back; is "$(version)" 0.20.4-fork.1 "--back"
    works "$update" --back; is "$(version)" 0.20.4-fork.2 "--back again"
    mv "$t/web.off" "$t/web"
    ok "$1: goes back and forth without a network"

    release TRoUkI/muxin 0.20.4-fork.3 0.20.4-fork.3
    for f in "$t/web/TRoUkI/muxin/releases/download/0.20.4-fork.3"/Muxin-*; do echo cut >> "$f"; done
    refuses "doesn't match its checksum" "$update"; is "$(version)" 0.20.4-fork.2 "after a damaged download"
    release TRoUkI/muxin 0.20.4-fork.4 0.20.4-fork.4 0.9.9
    refuses "doesn't start here" "$update"; is "$(version)" 0.20.4-fork.2 "after a build that isn't the one named"
    latest TRoUkI/muxin v0.21.0
    refuses "isn't one of its own versions" "$update"; is "$(version)" 0.20.4-fork.2 "after an official release on the fork"
    echo '{"message":"Not Found"}' > "$t/api/TRoUkI/muxin/releases/latest"
    refuses "has no version in it" "$update"
    rm "$t/api/TRoUkI/muxin/releases/latest"
    refuses "couldn't get" "$update"; is "$(version)" 0.20.4-fork.2 "without GitHub"
    ok "$1: a bad download, build or answer changes nothing"

    release TRoUkI/muxin 0.20.4-fork.5 0.20.4-fork.5
    # Only the wait is shortened.
    sed 's/^        sleep 1$/        :/' "$update" > "$t/quick"; chmod +x "$t/quick"
    touch "$HOME/stuck"
    refuses "didn't quit, so nothing was changed" "$t/quick"; is "$(version)" 0.20.4-fork.2 "while the app won't quit"
    rm "$HOME/stuck"
    ok "$1: an app that doesn't quit is left alone"

    mkdir -p "$t/brews/Caskroom/muxin"
    refuses "brew uninstall --cask muxin" "$update"; is "$(version)" 0.20.4-fork.2 "with Homebrew's copy there"
    rmdir "$t/brews/Caskroom/muxin"
    ok "$1: Homebrew's copy has to go first"

    # Installed a day apart, the first ones longer ago.
    touch -d 2025-12-01 "$kept/0.20.4-fork.1"; touch -d 2025-12-02 "$kept/0.20.4-fork.2"
    for n in 5 6 7 8; do release TRoUkI/muxin 0.20.4-fork.$n 0.20.4-fork.$n; works "$update"; touch -d "2026-01-0$n" "$kept/0.20.4-fork.$n"; done
    works "$update" 0.20.4-fork.7
    is "$(ls "$kept" | tr '\n' ' ')" "0.20.4-fork.6 0.20.4-fork.7 0.20.4-fork.8 previous " "what's kept"
    ok "$1: keeps three versions"

    echo "# newer" >> "$t/web/TRoUkI/muxin/releases/download/0.20.4-fork.8/muxin-update"
    works "$update"; ! grep -q '^# newer' "$update" || fail "took a script that doesn't match"
    sums "$t/web/TRoUkI/muxin/releases/download/0.20.4-fork.8"
    works "$update" 0.20.4-fork.7
    mv "$kept/0.20.4-fork.8" "$t/moved"; works "$update"
    grep -q '^# newer' "$update" || fail "the script didn't update itself"
    [ -x "$update" ] || fail "the script can't run any more"
    ok "$1: updates itself, only from a file that matches"
}

test_update() {
    new_home
    program=$HOME/.local/share/muxin-app/muxin
    common linux
    release LumaryLabsLLC/muxin v0.20.4 0.20.4
    works "$update" --official; is "$(version)" 0.20.4 "--official"
    works "$update" --official; grep -q "already installed" "$t/out" || fail "--official twice"
    works "$update" --back; is "$(version)" 0.20.4-fork.8 "back from the official one"
    ok "linux: to the official Muxin and back"
}

mac_tools() {
    mkdir -p "$t/mac"
    cat > "$t/mac/uname" <<'X'
#!/bin/sh
case "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac
X
    # zips are tars here.
    cat > "$t/mac/ditto" <<'X'
#!/bin/sh
if [ "$1" = -x ]; then exec tar -xf "$3" -C "$4"; fi
exec tar -cf "$5" -C "$(dirname "$4")" "$(basename "$4")"
X
    cat > "$t/mac/open" <<'X'
#!/bin/sh
echo "$1" > "$HOME/opened"
X
    # Keeps who signed an app inside it. FAKE_CODESIGN_FAILS: what can't be signed.
    cat > "$t/mac/codesign" <<'X'
#!/bin/sh
who= how=sign last=
for a in "$@"; do
    [ "$last" != -s ] || who=$a
    case $a in --verify) how=verify ;; -d) how=show ;; esac
    last=$a
done
case $how in
    verify) [ -d "$last" ] ;;
    show) echo "designated => certificate leaf = H\"$(cat "$last/Contents/signer")\"" ;;
    sign)
        case $last in *"${FAKE_CODESIGN_FAILS:-nothing}") echo "$last: errSecInternalComponent" >&2; exit 1 ;; esac
        [ ! -d "$last" ] || echo "$who" > "$last/Contents/signer" ;;
esac
X
    # Homebrew puts the official app in place, unless one is there or FAKE_BREW_FAILS.
    cat > "$t/mac/brew" <<X
#!/bin/sh
[ -z "\${FAKE_BREW_FAILS:-}" ] && [ ! -e "$t/apps/Muxin.app" ] || exit 1
cp -R "$t/official.app" "$t/apps/Muxin.app"
X
    chmod +x "$t"/mac/*
}

test_mac() {
    new_home; mac_tools
    PATH=$t/mac:$real_path
    program=$t/apps/Muxin.app/Contents/MacOS/muxin
    common mac
    touch "$HOME/running"; works "$update" --back
    is "$(cat "$HOME/opened")" "$t/apps/Muxin.app" "the app opens again"
    ok "mac: opens the app again when it was running"

    now=$(version)
    mkdir -p "$t/official.app/Contents/MacOS"; fake_muxin "$t/official.app/Contents/MacOS/muxin" 0.20.4
    export FAKE_BREW_FAILS=1
    refuses "Homebrew couldn't install it" "$update" --official; is "$(version)" "$now" "after Homebrew failed"
    unset FAKE_BREW_FAILS
    works "$update" --official; is "$(version)" 0.20.4 "--official"
    is "$(ls -A "$t/apps")" Muxin.app "the apps folder"
    ok "mac: to the official Muxin, and the fork stays when that fails"
    PATH=$real_path
}

test_release() {
    new_home; mac_tools
    id=ABCDEF0123456789ABCDEF0123456789ABCDEF01
    mkdir -p "$t/tools" "$t/boxtools" "$t/box" "$t/gh" "$HOME/.config/muxin-fork"
    # Muxin's scripts pass bsdtar an option GNU tar doesn't have.
    cat > "$t/mac/tar" <<X
#!/bin/sh
for a in "\$@"; do shift; [ "\$a" = --no-mac-metadata ] || set -- "\$@" "\$a"; done
PATH='$real_path' exec tar "\$@"
X
    # Every agent build comes out different, like two real ones can.
    cat > "$t/tools/cargo" <<'X'
#!/bin/sh
cmd=$1 target= agent= last=
for a in "$@"; do [ "$last" != --target ] || target=$a/; [ "$a" != muxen-agent ] || agent=1; last=$a; done
case $cmd in
    test) echo tested >> "$HOME/tested" ;;
    build | zigbuild)
        mkdir -p "target/${target}release"
        if [ -n "$agent" ]; then
            for f in muxen-agent muxen-agent.exe; do echo "agent $target $(od -An -N8 -tx1 /dev/urandom)" > "target/${target}release/$f"; done
        else
            printf '#!/bin/sh\n[ "$1" != quit ] || { echo "Muxin isn'"'"'t running."; exit; }\necho "muxin %s"\n' "$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)" > "target/${target}release/muxin"
            chmod +x "target/${target}release/muxin"
        fi ;;
esac
X
    cat > "$t/tools/rustup" <<'X'
#!/bin/sh
printf '%s\n' aarch64-apple-darwin x86_64-apple-darwin x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-gnu $FAKE_LAST_TARGET
X
    cat > "$t/tools/security" <<X
#!/bin/sh
echo '  1) $id "Muxin fork"'
X
    # The Linux computer: another home, without the Mac's tools.
    cat > "$t/tools/ssh" <<X
#!/bin/sh
while [ "\$1" = -o ]; do shift 2; done
[ "\$1" = me@box ] || exit 255
[ -z "\${FAKE_BOX_AGENT:-}" ] || case \$2 in *package-linux*) echo other > "$t/box/muxin-build/dist/agents/muxen-agent-linux-x86_64" ;; esac
cd '$t/box' || exit 1
HOME='$t/box' PATH='$t/boxtools:$real_path' exec sh -c "\$2"
X
    cp "$t/tools/cargo" "$t/boxtools/cargo"
    # GitHub: a folder. FAKE_UPLOAD_LOSES: a file that doesn't arrive.
    cat > "$t/tools/gh" <<X
#!/bin/sh
g='$t/gh'
echo "\$*" >> "\$g/calls"
[ "\$1" = release ] || exit 0
g=\$g/\$3
mkdir -p "\$g/files"
case "\$2 \$*" in
    view*isDraft*) cat "\$g/draft" 2>/dev/null ;;
    view*) ls "\$g/files" ;;
    create*) echo true > "\$g/draft" ;;
    edit*--draft=false*) echo false > "\$g/draft" ;;
    edit*) : ;;
    upload*) for f in "\$@"; do [ ! -f "\$f" ] || [ "\$(basename "\$f")" = "\${FAKE_UPLOAD_LOSES:-}" ] || cp "\$f" "\$g/files/"; done ;;
esac
X
    for tool in zig cargo-zigbuild; do printf '#!/bin/sh\n' > "$t/tools/$tool"; done
    chmod +x "$t"/tools/* "$t"/boxtools/* "$t/mac/tar"

    # A small copy of the repository, with the real scripts.
    repo=$t/repo
    mkdir -p "$repo/agent"
    (cd "$root" && cp -R --parents scripts agent/macos assets/linux assets/brand LICENSE NOTICE README.md THIRD_PARTY_NOTICES.md .gitignore "$repo")
    printf '[package]\nname = "muxin"\nversion = "0.20.4"\n' > "$repo/Cargo.toml"
    printf '[package]\nversion = "0.1.0"\n' > "$repo/agent/Cargo.toml"
    touch "$repo/Cargo.lock"
    export GIT_CONFIG_GLOBAL=/dev/null GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
    git init -q -b fork "$repo"; git -C "$repo" add -A; git -C "$repo" commit -qm start
    git init -q --bare "$t/github.git"
    git init -q "$t/upstream"; git -C "$t/upstream" commit -q --allow-empty -m x; git -C "$t/upstream" tag v0.20.4; git -C "$t/upstream" tag v0.9.0
    export MUXIN_RELEASE_UPSTREAM="$t/upstream" MUXIN_RELEASE_PUSH_TO="$t/github.git" FAKE_LAST_TARGET=aarch64-pc-windows-gnullvm
    make=$repo/scripts/fork/muxin-release
    head_of() { git -C "$repo" rev-parse HEAD; }
    before=$(head_of)

    PATH=$t/tools:$real_path
    refuses "Apple silicon Mac" "$make" 0.20.4-fork.1
    PATH=$t/tools:$t/mac:$real_path
    refuses "release.conf" "$make" 0.20.4-fork.1
    printf 'BOX=me@box\nSIGN_IDENTITY=%s\n' "$id" > "$HOME/.config/muxin-fork/release.conf"
    refuses "usage:" "$make" 0.20.5
    refuses "not 0.21.0" "$make" 0.21.0-fork.1
    export FAKE_LAST_TARGET=
    refuses "rustup target add aarch64-pc-windows-gnullvm" "$make" 0.20.4-fork.1
    export FAKE_LAST_TARGET=aarch64-pc-windows-gnullvm
    refuses "isn't built here yet" "$make" 0.20.4-fork.1 --publish
    echo x > "$repo/stray"; refuses "commit your changes" "$make" 0.20.4-fork.1; rm "$repo/stray"
    is "$(head_of)" "$before" "commits after refusing"
    ok "release: refuses before changing anything"

    # Muxin's bundle script only warns about this one.
    export FAKE_CODESIGN_FAILS=/Muxin.app
    refuses "isn't signed with your certificate" "$make" 0.20.4-fork.1
    export FAKE_CODESIGN_FAILS="/Muxin Agent.app"
    refuses "errSecInternalComponent" "$make" 0.20.4-fork.1
    unset FAKE_CODESIGN_FAILS
    export FAKE_BOX_AGENT=1
    refuses "has another muxen-agent-linux-x86_64" "$make" 0.20.4-fork.1
    unset FAKE_BOX_AGENT
    refuses "isn't built here yet" "$make" 0.20.4-fork.1 --publish
    ok "release: stops when signing fails or the agents differ"

    works "$make" 0.20.4-fork.1
    ! grep -q "upstream is at" "$t/out" || fail "a note about upstream, which is at the same version"
    out=$repo/dist/fork/0.20.4-fork.1
    is "$(cat "$out/commit")" "$(head_of)" "the commit built"
    (cd "$out" && sha256sum -c --quiet SHA256SUMS.txt) || fail checksums
    [ -s "$HOME/tested" ] || fail "didn't run the tests"
    [ ! -e "$t/gh/calls" ] || fail "asked GitHub before anyone said to publish"
    [ -z "$(git -C "$t/github.git" branch)" ] || fail "pushed before anyone said to publish"
    ok "release: builds both apps with the same agents, and publishes nothing by itself"

    export FAKE_UPLOAD_LOSES=Muxin-0.20.4-fork.1-linux-x86_64.tar.gz
    refuses "isn't in the draft" "$make" 0.20.4-fork.1 --publish
    unset FAKE_UPLOAD_LOSES
    is "$(cat "$t/gh/0.20.4-fork.1/draft")" true "a release missing a file"
    works "$make" 0.20.4-fork.1 --publish
    is "$(cat "$t/gh/0.20.4-fork.1/draft")" false "published"
    is "$(git -C "$t/github.git" rev-parse fork)" "$(head_of)" "the code on GitHub"
    refuses "already published" "$make" 0.20.4-fork.1 --publish
    ok "release: publishes only with every file there, and once"

    git -C "$t/upstream" tag v0.21.0
    works "$make" 0.20.4-fork.2 --skip-tests; grep -q "upstream is at 0.21.0" "$t/out" || fail "didn't say upstream is newer"
    echo x >> "$repo/dist/fork/0.20.4-fork.2/muxin-update"
    refuses "changed since they were built" "$make" 0.20.4-fork.2 --publish
    ok "release: says when upstream is newer, and won't publish changed files"

    # What was released installs, with the real updater and install.sh.
    mkdir -p "$t/web/TRoUkI/muxin/releases/download"; cp -R "$t/gh/0.20.4-fork.1/files" "$t/web/TRoUkI/muxin/releases/download/0.20.4-fork.1"; latest TRoUkI/muxin 0.20.4-fork.1
    works "$update"; is "$("$t/apps/Muxin.app/Contents/MacOS/muxin" --version)" "muxin 0.20.4-fork.1" "on a Mac"
    PATH=$real_path
    works "$update"; is "$("$HOME/.local/share/muxin-app/muxin" --version)" "muxin 0.20.4-fork.1" "on Linux"
    cmp "$t/apps/Muxin.app/Contents/Resources/agents/muxen-agent-linux-x86_64" "$HOME/.local/share/muxin-app/agents/muxen-agent-linux-x86_64" || fail "different agents installed"
    ok "release: installs on both, with the same agent"
}

# The first build and install on a Mac: nothing there but Homebrew, its Muxin and Xcode.
test_first() {
    test_release >/dev/null
    PATH=$t/tools:$t/mac:$real_path
    v=0.20.4-fork.3 id=ABCDEF0123456789ABCDEF0123456789ABCDEF01
    rm -rf "$HOME/.config/muxin-fork" "$HOME/.local" "$t/apps/Muxin.app" "$t/box/muxin-build"; : > "$t/did"
    program=$t/apps/Muxin.app/Contents/MacOS/muxin
    mkdir -p "$t/prefix/Cellar" "$t/later" "$t/box/llm/forks/muxin" "$t/box/llm/.rust/cargo" "$t/box/llm/.rust/rustup" "$HOME/Library/Keychains"
    # What's missing at first waits in later/ until brew installs it.
    mv "$t/tools/rustup" "$t/tools/zig" "$t/tools/cargo-zigbuild" "$t/later/"
    cat > "$t/later/rustup" <<X
#!/bin/sh
case "\$1 \$2" in
    "show active-toolchain") [ -e "$t/rust" ] ;;
    "default stable") echo "rust" >> "$t/did"; touch "$t/rust" ;;
    "target list") cat "$t/targets" 2>/dev/null || : ;;
    "target add") echo "target \$3" >> "$t/did"; echo "\$3" >> "$t/targets" ;;
esac
X
    printf '#!/bin/sh\necho "rustc 1.100.1 (x)"\n' > "$t/tools/rustc"
    cat > "$t/mac/brew" <<X
#!/bin/sh
case "\$*" in
    --prefix) echo "$t/prefix" ;;
    "install --cask "*) echo "brew back" >> "$t/did"; mkdir -p "$t/brews/Caskroom/muxin"; cp -R "$t/official.app" "$t/apps/Muxin.app" ;;
    install*) [ "\$2" != "\${FAKE_BREW_LACKS:-}" ] || exit 1; echo "brew \$2" >> "$t/did"; mv "$t/later/\$2" "$t/tools/" ;;
    "uninstall --cask muxin") echo "brew out" >> "$t/did"; rm -r "$t/brews/Caskroom/muxin" "$t/apps/Muxin.app" ;;
    *) echo "brew: \$*" >&2; exit 1 ;;
esac
X
    # The keychain: empty until something is imported. It lists an identity twice, as macOS does.
    cat > "$t/tools/security" <<X
#!/bin/sh
case \$1 in
    find-identity) [ ! -e "$t/key" ] || printf '  1) %s "Muxin Fork Signing" (CSSMERR_TP_NOT_TRUSTED)\n     1 identities found\n  1) %s "Muxin Fork Signing"\n' $id $id ;;
    import) /usr/bin/openssl pkcs12 -in "\$2" -passin "pass:\$6" -nokeys 2>/dev/null | grep -q "Muxin Fork Signing" || exit 1; echo certificate >> "$t/did"; touch "$t/key" ;;
esac
X
    printf '#!/bin/sh\n[ -z "${FAKE_NO_XCODE:-}" ]\n' > "$t/mac/xcrun"; cp "$t/mac/xcrun" "$t/mac/xcodebuild"
    printf '#!/bin/sh\necho "x x x x"; echo "disk 1 1 ${FAKE_FREE:-99999999} 1"\n' > "$t/mac/df"
    printf '#!/bin/sh\ncat "%s" 2>/dev/null || :\n' "$t/ps" > "$t/mac/ps"
    printf '#!/bin/sh\n[ "$1" = -i ] && shift; exec "$@"\n' > "$t/mac/caffeinate"
    chmod +x "$t"/later/* "$t"/tools/* "$t"/mac/*
    git -C "$repo" remote add origin me@box:llm/forks/muxin
    mkdir -p "$t/official.app/Contents/MacOS" "$t/brews/Caskroom/muxin"; fake_muxin "$t/official.app/Contents/MacOS/muxin" 0.20.4
    cp -R "$t/official.app" "$t/apps/Muxin.app"
    a=$repo/scripts/fork/mac-build b=$repo/scripts/fork/mac-install
    before=$(git -C "$repo" rev-parse HEAD); calls=$(wc -l < "$t/gh/calls")

    refuses "do part A first" "$b" $v
    git -C "$repo" remote set-url origin me@elsewhere:llm/forks/muxin; refuses "can't log in to me@elsewhere" "$a" $v
    git -C "$repo" remote set-url origin me@box:llm/forks/muxin
    export FAKE_NO_XCODE=1; refuses "Xcode isn't ready" "$a" $v; unset FAKE_NO_XCODE
    export FAKE_FREE=1000000; refuses "GB free" "$a" $v; unset FAKE_FREE
    chmod a-w "$t/prefix/Cellar"; [ -w "$t/prefix/Cellar" ] || refuses "other account" "$a" $v; chmod u+w "$t/prefix/Cellar"
    is "$(cat "$t/did")" "" "installed before everything was checked"
    export FAKE_BREW_LACKS=zig; refuses "couldn't install zig" "$a" $v; unset FAKE_BREW_LACKS
    export FAKE_CODESIGN_FAILS=/try; refuses "didn't let codesign" "$a" $v; unset FAKE_CODESIGN_FAILS
    is "$(git -C "$repo" rev-parse HEAD)" "$before" "commits before the build"
    is "$(version)" 0.20.4 "the installed app after part A stopped"
    ok "first: part A stops with a reason at what's missing"

    # In a terminal of its own, where muxin-release would ask about publishing.
    script -qec "'$a' $v" /dev/null > "$t/out" 2>&1 || fail "part A: $(tail -5 "$t/out")"
    grep -q "PART A IS DONE" "$t/out" || fail "part A's last line"
    ! grep -q "Publish .*\[y/N\]" "$t/out" || fail "part A asked about publishing"
    is "$(wc -l < "$t/gh/calls")" "$calls" "calls to GitHub"
    is "$(sort "$t/did" | uniq -d)" "" "installed twice"
    is "$(grep -c '^target' "$t/did") $(grep -c certificate "$t/did")" "6 1" "targets and certificates"
    grep -q "BOX_RUST='$t/box/llm/.rust'" "$HOME/.config/muxin-fork/release.conf" || fail "the Linux computer's Rust folder"
    is "$(version)" 0.20.4 "the installed app after part A"
    did=$(cat "$t/did"); head=$(git -C "$repo" rev-parse HEAD)
    works "$a" $v; grep -q "already built" "$t/out" || fail "built again"
    is "$(cat "$t/did") $(git -C "$repo" rev-parse HEAD)" "$did $head" "a second run"
    ok "first: part A installs what's missing once, builds, and never publishes"

    echo "other $t/apps/Muxin.app/Contents/MacOS/muxin" > "$t/ps"
    refuses "Muxin is open in: other" "$b" $v; is "$(version)" 0.20.4 "while Muxin is open"
    rm "$t/ps"; cp -R "$repo/dist" "$t/dist"
    echo x >> "$repo/dist/fork/$v/Muxin-$v-macos-arm64.zip"; refuses "changed since they were built" "$b" $v; is "$(version)" 0.20.4 "with a damaged build"
    rm -r "$repo/dist"; mv "$t/dist" "$repo/dist"
    # The swap itself fails: the app's folder check is the last thing before it.
    cp "$t/mac/codesign" "$t/codesign.ok"
    printf '#!/bin/sh\nexit 1\n' > "$t/mac/codesign"; refuses "Homebrew's is back" "$b" $v; is "$(version)" 0.20.4 "after the swap failed"
    mv "$t/codesign.ok" "$t/mac/codesign"; chmod +x "$t/mac/codesign"
    ok "first: part B refuses while Muxin is open, and puts Homebrew's back when it fails"

    echo "me $t/apps/Muxin.app/Contents/MacOS/muxin mcp" > "$t/ps"
    mv "$t/web" "$t/web.off"; works "$b" $v; mv "$t/web.off" "$t/web"
    is "$(version)" $v "part B"; [ ! -d "$t/brews/Caskroom/muxin" ] || fail "Homebrew's copy is still there"
    works "$HOME/.local/bin/muxin-update" --official; is "$(version)" 0.20.4 "back to the official one"
    ok "first: part B swaps without GitHub, and the way back works"
    PATH=$real_path
}

case "${1:-all}" in
    update) test_update ;;
    mac) test_mac ;;
    release) test_release ;;
    first) test_first ;;
    all) test_update; test_mac; test_release; test_first ;;
    *) echo "usage: scripts/fork/test.sh [update | mac | release | first]" >&2; exit 2 ;;
esac
echo "$count passed"
