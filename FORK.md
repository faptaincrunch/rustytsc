# This fork

[RustyTSC](https://github.com/HLalumiere/rustytsc) made faster and lighter for everyday work on
a Windows PC: email, documents, browsing. Each change is one commit on top of a RustyTSC
release, on the branch `lean`.

## Rules

1. Keep only changes with demonstrated benefits.
2. Preserve the original RustyTSC functionality wherever possible.
3. No new optimization experiments.
4. No unnecessary changes to FreeRDP's internals.
5. Test existing patches after upstream updates.
6. Remove any patch that stops providing a meaningful benefit.

## The changes

Speed and memory. "Alone" is what the change adds to the ones above it, measured on a 4-core
test machine.

| Commit | Alone | Files |
|---|---|---|
| RemoteFX Progressive decodes with SSE2 | 18 to 26% less processor time for a full-screen update | patch `0001`, `freerdp-sys/build.rs` |
| Progressive hands out its tiles in batches | About 60% less processor time for the smallest update (typing), 35 to 40% for 8 tiles, little for large ones | patch `0002` |
| Progressive keeps decoded pixels for a frame's tiles only | 14 to 25 MB less in a session at 2560x1440 | patch `0003` |
| Progressive's refinements read bits and skip zeros faster | About half the processor time for a mostly white screen, 6 to 18% less for a very busy one | patch `0005` |
| Give back the memory of GDI's picture. RustyTSC is taking it (#41): drop it once a release has it | 14 MB less in a session at 2560x1440 | `freerdp/src/gfx.rs` |

The first two together, in a real session (Windows 11, 2560x1440, video playing, 16 threads):
81% of a core before, 33% after, at 28 updates a second.

All of +v11 against RustyTSC 1.5.1 as released, on the Ryzen AI Max+ 388 against Windows 11 at
2560x1440 (2026-12-25; two runs of a minute each, the same content). What it saves depends on
what Windows sends as Progressive: pictures, not plain text or H.264.

| On screen | Processor, share of a core: 1.5.1 | +v11 | Memory: 1.5.1 | +v11 |
|---|---|---|---|---|
| Page with many pictures, scrolling | 19.6% | 9.0% | 196 MB | 170 MB |
| Video, sent as H.264 | 12.6% | 11.1% | 215 MB | 190 MB |
| Plain text, scrolling and typing | 3.8% | 4.0% | 106 MB | 84 MB |

Wanted for how it works, not for speed:

| Commit | Why |
|---|---|
| Name the fork's packages | Installs over RustyTSC's own; names the Ubuntu release it is for |
| Remmina's icon in red and gray | The fork's look |
| Open the connections directory without the keyring | An option, off by default: no unlock prompt |
| Connect opens full screen where that is set, on the connection or its group. RustyTSC is taking it (#43): drop it once a release has it | It opened in a tab whatever the setting |
| Progressive's transform with AVX2 | The owner's choice for this package. Only 0 to 3% less processor time, and the program then needs a processor with AVX2 (patch `0004`) |

## Taking a new RustyTSC release

Follow releases, not every commit. On the Ubuntu release the package is for (26.10 now), with
`origin` as RustyTSC:

```
git fetch origin --tags
git switch -c lean-NEW vNEW            # the new release's tag
git submodule update --init
git cherry-pick vOLD..lean             # vOLD: the release lean is on now
```

A commit that conflicts: adapt it if that takes minutes. Drop it (`git cherry-pick --skip`) if
RustyTSC or FreeRDP now does the same, or if a patch needs real work again. Patches go from the
last to the first: `0003` needs `0002` before it, `0004` needs `0001`, and `0005` needs
`0003`.

Raise the number after `+v` in `scripts/package.sh`, then run every check below.

## The checks

Run them in this order. A check that fails stops the update.

| | Command | Passes when | Time |
|---|---|---|---|
| 1 | `scripts/check-patches.sh` | It ends with `PASS`, and `KEEP` for every patch | 5 min |
| 2 | `cargo test -p rustytsc -p rustytsc-session -p freerdp -p freerdp-sys -p directory` | 0 failed | 10 min |
| 3 | `cargo build -p rustytsc-session && scripts/rt-server-smoke.sh` | No `FAIL` line: signing in, wrong passwords, ending | 5 min |
| 4 | `scripts/gfx-smoke.sh` | No `FAIL` line: pictures, H.264, pacing (`SKIP: H4` is expected) | 5 min |
| 5 | `scripts/package.sh --deb --out=/tmp/out && sudo apt install /tmp/out/rustytsc_*.deb` | It installs | 10 min |
| 6 | The check on the real session, below | Within its limits | 5 min |

Use the Rust version of `.github/workflows/ci.yml` (`RUST_TOOLCHAIN`) for all of them: 1.6.1's
tests don't build with 1.97.

Checks 3 and 4 look for the program in `$CARGO_TARGET_DIR/debug` (by default
`~/.cache/rustytsc/target`): set the same `CARGO_TARGET_DIR` for all of them.

Check 1 builds FreeRDP without the patches, then with one more at a time, decodes the same
pictures with each build, and compares every pixel. It answers for every patch:

- `FAIL`: the patch doesn't apply, or changes the picture. Don't ship it.
- `DROP`: it no longer reaches its limit. If a second run on an idle computer says so too,
  delete the patch file.
- `KEEP`: it is still worth having.

| Patch | Measured on | Last result | Limit |
|---|---|---|---|
| `0001` | Processor time of a full-screen update | 18% less | 10% |
| `0002` | Processor time of a one-tile update, as in typing | 62% less | 25% |
| `0003` | Memory of the decoder | 22% less | 10% |
| `0004` | Processor time of a full-screen update | 2% less | not 5% slower: kept by choice, not for its gain |
| `0005` | Processor time of a whole screen that is mostly white, with about as little data a tile as a real session | 49 to 55% less | 25% |

GDI's picture has no command of its own: check 6 covers it.

## The check on the real session

Connect full screen, at the same size as last time, and play the same video in a window for a
minute with the statistics shown. Run this in a terminal and go back to the session within 10
seconds, so it stays on screen:

```
sleep 10; p=$(pgrep -f ^/usr/bin/rustytsc-session | head -1); t() { awk '{print $14+$15}' /proc/$p/stat; }; a=$(t); sleep 60; b=$(t); echo "CPU $(( (b-a)*100/60/$(getconf CLK_TCK) ))% of a core, memory $(awk '/^Private_Dirty/{print int($2/1024)}' /proc/$p/smaps_rollup) MB"
```

Read the updates a second from the statistics, and divide: CPU % x 10 / updates a second is the
milliseconds of processor time per update.

| | With the patches | Without | Fails above |
|---|---|---|---|
| Processor time per update, video playing | 12 ms | 28 ms | 18 ms |
| Memory | write down the first result | | 15 MB more than that |

These are for the Ryzen AI Max+ 388 at 2560x1440. Then scroll a long page and type in a document
for a minute: anything that looks torn, stale or slow fails.

To see what the patches are worth there, move `crates/freerdp-sys/patches/*.patch` elsewhere,
build and install the package, and run the check again.

## Tried and taken out

These stay in older branches, in case they are wanted again.

| What | Why it isn't here | Branch |
|---|---|---|
| Full-color H.264 (AVC444v2) combined faster | Windows sends it only with a policy that isn't set | `lean-v8` |
| Video kept on the graphics card | No difference in a real session: 2 to 4% of the data was H.264. RustyTSC 1.6.1 does it itself | `gpu-video` |
| FreeRDP arranged by a run of its decoder (PGO), and built for Zen 5 only | 0 to 8% more processor time on the test machine, not less | `try-tuned` |
| Keyboard and mouse over UDP | Slower than TCP on a lossy link | `udp-input` |
| The before-and-after switch and the video test | Only for measuring | `compare-decode`, `video-test` |
