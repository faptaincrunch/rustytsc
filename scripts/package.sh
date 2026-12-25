#!/usr/bin/env bash
# Builds rustytsc for release and installs it into a staging folder laid out as /usr,
# then packs that into a .deb and/or an .rpm.
#
#   scripts/package.sh                  # stage only: dist/stage
#   scripts/package.sh --deb            # and dist/rustytsc_VERSION+DISTRO_ARCH.deb (needs dpkg-deb)
#   scripts/package.sh --rpm            # and dist/rustytsc-VERSION-1.ARCH.rpm (needs rpmbuild)
#   scripts/package.sh --out=DIR        # somewhere other than dist/
#   scripts/package.sh --features=LIST  # with these of cargo's (scripts/appimage.sh)
#
# The vendored FreeRDP goes in /usr/lib/rustytsc, private to us (beside a distro's own
# FreeRDP, never instead of it); rustytsc-session finds it through its RUNPATH
# ($ORIGIN/../lib/rustytsc). Build the .deb on the Debian or Ubuntu release it is for,
# and the .rpm on the Fedora release: dependencies are read from the libraries the
# build linked against. DISTRO in the .deb's version is that release (ubuntu24.04,
# debian13): each has a package of its own, and an upgrade of the distribution finds the
# next one's newer.
set -euo pipefail

NAME=io.github.hlalumiere.rustytsc
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="$here/dist"
deb=0
rpm=0
features=()
for arg in "$@"; do
    case "$arg" in
        --deb) deb=1 ;;
        --rpm) rpm=1 ;;
        --out=*) out="${arg#--out=}" ;;
        --features=*) features=("$arg") ;;
        -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done
cd "$here"
[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[ -n "$version" ] || { echo "no version in Cargo.toml" >&2; exit 1; }
# Software centres show the metainfo's newest release as the version.
grep -q "<release version=\"$version\"" "data/$NAME.metainfo.xml" || {
    echo "data/$NAME.metainfo.xml has no <release version=\"$version\">: add it first" >&2
    exit 1
}

echo "==> Building rustytsc $version (release)"
export RUSTYTSC_FREERDP_RPATH='$ORIGIN/../lib/rustytsc'
json="$(mktemp)"
trap 'rm -f "$json"' EXIT
cargo build --release --locked -p rustytsc -p rustytsc-session "${features[@]}" --message-format=json-render-diagnostics >"$json"
target="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/release"
# Where the build script put FreeRDP (the latest run of freerdp-sys's build script).
freerdp="$(grep '"reason":"build-script-executed"' "$json" | grep '"package_id":"[^"]*freerdp-sys' | sed -n 's/.*"out_dir":"\([^"]*\)".*/\1/p' | tail -1)/lib"
[ -f "$freerdp/libfreerdp3.so.3" ] || { echo "FreeRDP's libraries aren't in $freerdp" >&2; exit 1; }

stage="$out/stage"
echo "==> Staging into $stage"
rm -rf "$stage"
install -Dm755 -s "$target/rustytsc" "$stage/usr/bin/rustytsc"
install -Dm755 -s "$target/rustytsc-session" "$stage/usr/bin/rustytsc-session"
for lib in libfreerdp3.so.3 libfreerdp-client3.so.3 libwinpr3.so.3; do
    install -Dm644 "$(readlink -f "$freerdp/$lib")" "$stage/usr/lib/rustytsc/$lib"
    strip --strip-unneeded "$stage/usr/lib/rustytsc/$lib"
done
install -Dm644 "data/$NAME.desktop" "$stage/usr/share/applications/$NAME.desktop"
install -Dm644 "data/$NAME.metainfo.xml" "$stage/usr/share/metainfo/$NAME.metainfo.xml"
install -Dm644 "data/$NAME.mime.xml" "$stage/usr/share/mime/packages/$NAME.xml"
install -Dm644 "data/icons/$NAME.svg" "$stage/usr/share/icons/hicolor/scalable/apps/$NAME.svg"
for png in data/icons/hicolor/*/apps/"$NAME.png"; do
    size="$(basename "$(dirname "$(dirname "$png")")")"
    install -Dm644 "$png" "$stage/usr/share/icons/hicolor/$size/apps/$NAME.png"
done
doc="$stage/usr/share/doc/rustytsc"
install -Dm644 README.md "$doc/README.md"
install -Dm644 LICENSE-MIT "$doc/LICENSE-MIT"
install -Dm644 LICENSE-APACHE "$doc/LICENSE-APACHE"
install -Dm644 data/icons/LICENSE.md "$doc/ICON-LICENSE.md"
if [ -f dist/THIRD-PARTY-NOTICES.md ]; then
    install -Dm644 dist/THIRD-PARTY-NOTICES.md "$doc/THIRD-PARTY-NOTICES.md"
else
    echo "    (no dist/THIRD-PARTY-NOTICES.md: run scripts/notices.sh first for a release)"
fi
# rustytsc-session loads all three from beside it, and nothing points at the build.
# (FreeRDP's CMake gives its libraries $ORIGIN/../lib, which is /usr/lib here: harmless,
# since rustytsc-session names all three itself and they load from its RUNPATH first.)
found="$(LD_LIBRARY_PATH= ldd "$stage/usr/bin/rustytsc-session" | grep -c "$stage/usr/bin/../lib/rustytsc/lib" || true)"
[ "$found" = 3 ] || {
    echo "rustytsc-session loads $found of FreeRDP's 3 libraries from the staged /usr/lib/rustytsc" >&2
    exit 1
}
# Every entry of every rpath, not only the first: one naming a build folder (or an empty
# one, the current directory) would have the installed files search there.
rpaths="$(readelf -d "$stage"/usr/bin/* "$stage"/usr/lib/rustytsc/* | grep -E 'R(UN)?PATH' || true)"
if sed -n 's/.*R\(UN\)\{0,1\}PATH.*\[\(.*\)\]/\2/p' <<<"$rpaths" | tr ':' '\n' | grep -qv '^\$ORIGIN\(/\|$\)'; then
    echo "a staged file has an rpath entry other than \$ORIGIN:" >&2
    echo "$rpaths" >&2
    exit 1
fi
# Nor any other path of the build's folder: FreeRDP looks for add-ins to load and for
# settings where its build says (crates/freerdp-sys/build.rs).
for lib in "$stage"/usr/lib/rustytsc/*.so.3; do
    if grep -qaF "$(dirname "$freerdp")" "$lib"; then
        echo "$(basename "$lib") names the folder it was built in, $(dirname "$freerdp"):" >&2
        strings "$lib" | grep -F "$(dirname "$freerdp")" | head -5 >&2
        exit 1
    fi
done
# FreeRDP reads what a server sends: its libraries must have the protections its build asks
# for (crates/freerdp-sys/build.rs), whatever the compiler's own defaults are here.
for lib in "$stage"/usr/lib/rustytsc/*.so.3; do
    symbols="$(readelf -W --dyn-syms "$lib")"
    missing=
    grep -q '__stack_chk_fail' <<<"$symbols" || missing+=" stack-protector"
    grep -qE '_chk(@|$)' <<<"$symbols" || missing+=" fortify"
    readelf -dW "$lib" | grep -E '\(FLAGS|BIND_NOW' | grep -q NOW || missing+=" bind-now"
    [ -z "$missing" ] || { echo "$(basename "$lib") was built without:$missing" >&2; exit 1; }
done

summary="Remote Desktop (RDP) and VNC client for Wayland, like Windows' mstsc"
description="A connection dialog and .rdp files as mstsc has them, a connection manager
with sessions in tabs, full screen across monitors, RemoteApp windows, GPU-drawn H.264,
and redirection of sound, clipboard, drives, printers, cameras and USB devices.
VNC servers too, in the same dialog, manager and windows."

if [ "$deb" = 1 ]; then
    arch="$(dpkg --print-architecture)"
    distro="$(. /etc/os-release && echo "${ID:-}${VERSION_ID:-${VERSION_CODENAME:-}}")"
    [[ "$distro" =~ ^[a-z0-9.]+$ ]] || { echo "no release to name the .deb for in /etc/os-release: '$distro'" >&2; exit 1; }
    # This fork's package: +vNUMBER sorts it after RustyTSC's own for the same release.
    debversion="$version+v17.$distro"
    echo "==> Building the .deb ($debversion, $arch)"
    work="$(mktemp -d)"
    mkdir -p "$work/debian"
    echo "Source: rustytsc" >"$work/debian/control"
    # Our FreeRDP is in the package: where the system has its own (its -dev packages),
    # dpkg-shlibdeps would name those packages for our private libraries.
    deps="$(cd "$work" && dpkg-shlibdeps -O --ignore-missing-info -l"$stage/usr/lib/rustytsc" \
        -xlibfreerdp3-3 -xlibfreerdp-client3-3 -xlibwinpr3-3 \
        "$stage/usr/bin/rustytsc" "$stage/usr/bin/rustytsc-session" "$stage"/usr/lib/rustytsc/*.so.3 2>"$work/errors" \
        | sed -n 's/^shlibs:Depends=//p')" || { cat "$work/errors" >&2; exit 1; }
    [ -n "$deps" ] || { cat "$work/errors" >&2; echo "dpkg-shlibdeps named no library" >&2; exit 1; }
    if grep -q -E 'freerdp|winpr' <<<"$deps"; then
        echo "the .deb would depend on a distro FreeRDP: $deps" >&2
        exit 1
    fi
    rm -rf "$work"
    # Loaded at run time (dlopen), so not among the libraries the programs name: libsecret
    # for saved passwords, and PipeWire's client for sound with less delay than PulseAudio's.
    deps="$deps, libsecret-1-0"
    pkg="$out/deb"
    rm -rf "$pkg"
    cp -a "$stage" "$pkg"
    mkdir -p "$pkg/DEBIAN"
    {
        echo "Package: rustytsc"
        echo "Version: $debversion"
        echo "Architecture: $arch"
        echo "Maintainer: HLalumiere <https://github.com/HLalumiere>"
        echo "Installed-Size: $(du -sk --exclude=DEBIAN "$pkg" | cut -f1)"
        echo "Depends: $deps"
        echo "Recommends: gnome-keyring | kwalletmanager, libpipewire-0.3-0t64 | libpipewire-0.3-0"
        echo "Section: net"
        echo "Priority: optional"
        echo "Homepage: https://github.com/HLalumiere/rustytsc"
        echo "Description: $summary"
        sed 's/^/ /' <<<"$description"
    } >"$pkg/DEBIAN/control"
    dpkg-deb --root-owner-group -Zxz --build "$pkg" "$out/rustytsc_${debversion}_${arch}.deb" >/dev/null
    rm -rf "$pkg"
    echo "    $out/rustytsc_${debversion}_${arch}.deb"
fi

if [ "$rpm" = 1 ]; then
    echo "==> Building the .rpm"
    top="$(mktemp -d)"
    mkdir -p "$top/SPECS"
    # The staged tree is the payload; rpmbuild finds the libraries' dependencies itself.
    cat >"$top/SPECS/rustytsc.spec" <<EOF
Name:           rustytsc
Version:        $version
Release:        1%{?dist}
Summary:        $summary
License:        MIT OR Apache-2.0
URL:            https://github.com/HLalumiere/rustytsc
Recommends:     (gnome-keyring or kf6-kwallet)
# Loaded at run time (dlopen), so rpmbuild doesn't find them: libsecret for saved
# passwords, PipeWire's client for sound with less delay than PulseAudio's.
Requires:       libsecret%{?_isa}
Recommends:     pipewire-libs%{?_isa}
# The private FreeRDP isn't offered to other packages.
%global __provides_exclude_from ^/usr/lib/rustytsc/.*\$
%global __requires_exclude ^lib(freerdp|freerdp-client|winpr)3[.]so.*\$
%global debug_package %{nil}
%global __strip /bin/true

%description
$description

%install
cp -a "$stage"/. %{buildroot}/

%files
/usr/bin/rustytsc
/usr/bin/rustytsc-session
/usr/lib/rustytsc
/usr/share/applications/$NAME.desktop
/usr/share/metainfo/$NAME.metainfo.xml
/usr/share/mime/packages/$NAME.xml
/usr/share/icons/hicolor/*/apps/$NAME.*
%doc /usr/share/doc/rustytsc
EOF
    rpmbuild --quiet -bb --define "_topdir $top" --define "_rpmdir $out" --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" "$top/SPECS/rustytsc.spec"
    rm -rf "$top"
    ls "$out"/rustytsc-"$version"-*.rpm | sed 's/^/    /'
fi
