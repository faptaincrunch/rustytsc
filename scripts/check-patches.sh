#!/usr/bin/env bash
# What each patch of this fork to FreeRDP (crates/freerdp-sys/patches) is worth, on this
# machine: builds vendor/FreeRDP without them, then with one more at a time, and decodes the
# same pictures with every build (scripts/check-patches.c). FORK.md says when to run it and
# what to do with the answer.
#
#   scripts/check-patches.sh [FOLDER]     FOLDER: where to build (default: a temporary one)
#
# FAIL, and exit 1: a patch doesn't apply, or changes a picture. DROP, and exit 3: a patch no
# longer reaches its limit below. Run it on an idle computer; a DROP counts when it comes twice.
# Needs what building the app needs (cmake, ninja, a C compiler, patch). About 5 minutes.
set -eu -o pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
patches=$root/crates/freerdp-sys/patches
if [ $# -gt 0 ]; then
    mkdir -p "$1"
    work=$(cd "$1" && pwd)
else
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
fi

# Patch, the measure it is there for, and the least it must take off it, in percent.
# cpu-1 and cpu-880: processor time of an update of 1 and of 880 tiles (64x64 pixels each);
# page: the same for a whole screen of a mostly white page, with as little data a tile as in a
# real session (about 110 bytes);
# memory: what the decoder holds after small updates at 2560x1440.
# 0004 is kept by choice, so it only must not be slower.
limits="0001 cpu-880 10
0002 cpu-1 25
0003 memory 10
0004 cpu-880 -5
0005 page 25
0006 cpu-880 10"

rm -rf "$work/src" "$work/build"
mkdir -p "$work/src"
cp -r "$root/vendor/FreeRDP/." "$work/src"
rm -rf "$work/src/.git"

echo "configuring FreeRDP (log: $work/build.log)"
off=(BUILD_TESTING WITH_CLIENT WITH_SERVER WITH_CHANNELS WITH_X11 WITH_WAYLAND WITH_MANPAGES
    WITH_WINPR_TOOLS WITH_FFMPEG WITH_SWSCALE WITH_FUSE WITH_KRB5 WITH_AAD WITH_PCSC
    WITH_SMARTCARD_PCSC WITH_CUPS WITH_ALSA WITH_PULSE WITH_OSS WITH_CCACHE WITH_JPEG WITH_OPUS)
options=("${off[@]/#/-D}")
options=("${options[@]/%/=OFF}")
cmake -G Ninja -S "$work/src" -B "$work/build" -DCMAKE_BUILD_TYPE=RelWithDebInfo -DWITH_SIMD=ON \
    "${options[@]}" > "$work/build.log" 2>&1 || { tail -20 "$work/build.log"; exit 1; }

# build NAME: the library as the sources are now, kept in $work/NAME.
build() {
    echo "building: $1"
    ninja -C "$work/build" freerdp winpr >> "$work/build.log" 2>&1 || { tail -30 "$work/build.log"; exit 1; }
    rm -rf "${work:?}/$1"
    mkdir "$work/$1"
    cp -L "$work"/build/libfreerdp/libfreerdp3.so.3 "$work"/build/winpr/libwinpr/libwinpr3.so.3 "$work/$1/"
}

builds=(none)
build none
for file in "$patches"/*.patch; do
    name=$(basename "$file" .patch)
    if ! patch -p1 --forward --fuzz=0 --batch -d "$work/src" -i "$file" >> "$work/build.log" 2>&1; then
        echo "FAIL: $name doesn't apply to vendor/FreeRDP"
        exit 1
    fi
    build "$name"
    builds+=("$name")
done

cc -std=gnu11 -O2 -I"$work/src/include" -I"$work/src/winpr/include" -I"$work/build/include" \
    -I"$work/build/winpr/include" "$root/scripts/check-patches.c" -o "$work/check" \
    "$work/none/libfreerdp3.so.3" "$work/none/libwinpr3.so.3"

echo "measuring"
rm -f "$work"/*.result
for round in 1 2 3; do
    for b in "${builds[@]}"; do
        WLOG_LEVEL=OFF LD_LIBRARY_PATH="$work/$b" "$work/check" >> "$work/$b.result"
    done
done

# value BUILD MEASURE: the lowest of the rounds.
value() {
    case $2 in
        cpu-*) awk -v n="${2#cpu-}" '$1 == "update" && $2 == n { print $3 }' "$work/$1.result" ;;
        time-*) awk -v n="${2#time-}" '$1 == "update" && $2 == n { print $4 }' "$work/$1.result" ;;
        page) awk '$1 == "page" { print $2 }' "$work/$1.result" ;;
        memory) awk '$1 == "memory" { print $2 }' "$work/$1.result" ;;
    esac | sort -n | head -1
}

echo
printf '%-38s %10s %10s %10s %10s %10s %10s %9s\n' "patches up to" "1 tile" "8 tiles" "160 tiles" "880 tiles" "880, time" "white page" memory
for b in "${builds[@]}"; do
    printf '%-38s %7s us %7s us %7s us %7s us %7s us %7s us %6s MB\n' "$b" "$(value "$b" cpu-1)" "$(value "$b" cpu-8)" \
        "$(value "$b" cpu-160)" "$(value "$b" cpu-880)" "$(value "$b" time-880)" "$(value "$b" page)" "$(( $(value "$b" memory) / 1024 ))"
done
echo "(processor time of an update, but for \"time\": its median time)"
echo

status=0
before=none
for b in "${builds[@]:1}"; do
    if [ "$(grep '^picture' "$work/$b.result" | sort -u)" != "$(grep '^picture' "$work/none.result" | sort -u)" ]; then
        echo "FAIL: $b changes the picture"
        status=1
    fi
    read -r _ measure least < <(grep "^${b%%-*} " <<< "$limits" || echo "- cpu-880 5")
    old=$(value "$before" "$measure") new=$(value "$b" "$measure")
    less=$(( (old - new) * 100 / old ))
    if [ "$less" -ge "$least" ]; then
        echo "KEEP: $b: $measure $less% less (at least $least%)"
    else
        echo "DROP: $b: $measure $less% less (at least $least%)"
        [ $status = 0 ] && status=3
    fi
    before=$b
done
[ $status = 1 ] || echo "PASS: every build shows the same pictures"
exit $status
