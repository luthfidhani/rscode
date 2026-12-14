# Benchmark

RSCode against VS Code 1.150.0 and Zed 1.32.0, all packaged release builds, opening the VS Code 1.150.0 checkout (22408 files by `fd -H -t f`, a git repository with its `node_modules`), measured from outside with `port/tools/bench`. Median of 5 runs after one warm-up run per app, runs alternating between the apps, on 2026-12-14. Two RSCode builds ran in the same rounds: commit 434858bad42 (PR #511, gpui-fast c606fa6 and the latest crates) and the latest release, 1.150.0.1. VS Code and Zed are the same samples in both tables.

RSCode at commit 434858bad42:

| | RSCode 434858bad42 | VS Code 1.150.0 | Zed 1.32.0 |
|---|---|---|---|
| Window with the folder | 0.57 s | 0.72 s | 0.66 s |
| Ready (CPU settled) | 2.27 s | 12.23 s | 2.39 s |
| CPU time until ready | 1.34 s | 9.17 s | 1.87 s |
| Peak memory (footprint, all processes) | 223 MiB | 1203 MiB | 162 MiB |
| Peak memory (RSS, all processes) | 343 MiB | 2024 MiB | 276 MiB |
| Memory at 90 s (footprint, all processes) | 200 MiB | 716 MiB | 146 MiB |
| of which the extension host | 76 MiB | 111 MiB | - |
| Memory at 90 s (RSS, all processes) | 329 MiB | 1690 MiB | 224 MiB |
| Sum of each process's peak footprint | 369 MiB | 1580 MiB | 255 MiB |
| Sum of each process's peak RSS | 719 MiB | 2570 MiB | 498 MiB |
| Idle CPU, 60 to 90 s after launch | 0.7 % of a core | 0.6 % of a core | 0.7 % of a core |
| Quit | 0.14 s | 1.20 s | 0.28 s |

RSCode 1.150.0.1, the latest release:

| | RSCode 1.150.0.1 | VS Code 1.150.0 | Zed 1.32.0 |
|---|---|---|---|
| Window with the folder | 0.56 s | 0.72 s | 0.66 s |
| Ready (CPU settled) | 2.28 s | 12.23 s | 2.39 s |
| CPU time until ready | 1.30 s | 9.17 s | 1.87 s |
| Peak memory (footprint, all processes) | 232 MiB | 1203 MiB | 162 MiB |
| Peak memory (RSS, all processes) | 342 MiB | 2024 MiB | 276 MiB |
| Memory at 90 s (footprint, all processes) | 208 MiB | 716 MiB | 146 MiB |
| of which the extension host | 74 MiB | 111 MiB | - |
| Memory at 90 s (RSS, all processes) | 329 MiB | 1690 MiB | 224 MiB |
| Sum of each process's peak footprint | 369 MiB | 1580 MiB | 255 MiB |
| Sum of each process's peak RSS | 718 MiB | 2570 MiB | 498 MiB |
| Idle CPU, 60 to 90 s after launch | 0.4 % of a core | 0.6 % of a core | 0.7 % of a core |
| Quit | 0.13 s | 1.20 s | 0.28 s |

Setup:

- Machine: Mac Studio, Apple M1 Max (10 cores), 32 GB, macOS 27.2.1. The Studio ran no other build during the run: the highest 1-minute load average of each run was 2.9 to 8.3. Memory pressure was normal (level 1) in every run, the compressor held 3.0 to 3.4 GiB and swap was 0.
- RSCode 434858bad42: the GitHub release 1.150.0.1 app (`RSCode-1.150.0.1-darwin-arm64.zip`) with its binary and `out-exthost/bootstrap-exthost.js` replaced by the commit's release build (`cargo gc build --release -p app`) and `port/tools/build-exthost` bundle, signed again ad hoc. A `port/tools/package-app` on the Studio has no `node_modules`, so its git extension does not activate (`port/notes.md`, "Zed gate, peak memory").
- RSCode 1.150.0.1: the GitHub release app as downloaded.
- VS Code: the official 1.150.0 darwin-arm64 build in `/Applications/Visual Studio Code.app`, started with `--disable-extension GitHub.copilot-chat`: the port leaves Copilot Chat out by decision (`port/notes.md`), so both run the same built-in extensions.
- Zed: the official 1.32.0 darwin-aarch64 build in `/Applications/Zed.app`, started by `port/tools/bench-zed`: AI features, updates and telemetry off.
- All: default settings except `"chat.disableAIFeatures": true` (without it VS Code opens its Copilot sign-in dialog on every start of a fresh profile and keeps a core busy drawing it), `--disable-workspace-trust` for RSCode and VS Code (otherwise both open the folder in Restricted Mode, without git and most extensions), an empty extensions folder, and one user data folder per app for all its runs, so caches are warm after the warm-up.

Method (`port/tools/bench`, header): window is launch to the first on-screen window of the launched process; ready is launch to the start of the first 2 s after the window in which the process tree used under 10% of a core in each 0.5 s; CPU time is the tree's at ready, without processes that exited before; idle CPU is the tree's from 60 s to 90 s after launch; quit is the quit Apple event until every process of the tree is gone.

Memory, plainly:

- Peak or snapshot: both. `port/tools/bench-memory.swift` reads every process of the tree with `proc_pid_rusage` (`RUSAGE_INFO_V4`) from launch to the end of the idle window, 90 s after launch: every 250 ms, and at once when a process of the tree forks or exits. Peak memory is the largest tree sum of one such scan, a sum at one instant. Memory at 90 s is the last scan, the settled snapshot. The sums of each process's peak add every process's own maximum, whenever it happened, so they are higher than any instant: the kernel's lifetime peak footprint (`ri_lifetime_max_phys_footprint`) per process, and the largest RSS seen per process (the kernel keeps no RSS peak).
- Footprint or RSS: both. Footprint (`ri_phys_footprint`) is what Activity Monitor calls Memory and `footprint(1)` prints: the process's own dirty, compressed and GPU memory. RSS (`ri_resident_size`) is Activity Monitor's Real Memory: resident pages, with shared pages (frameworks, Electron's mapped files) counted again in every process that maps them, so the RSS sums overstate the memory a tree takes.
- Subprocesses: included. The tree is the launched process and every descendant, git, ripgrep, tsserver and the extension host among them; a process stays counted after its parent exits, and a child that exits between two scans is read once more as a zombie when it exits, so its kernel peak counts.
- Cache: warm. Each app's user data folder keeps its caches across runs, after one warm-up run, and the file cache is not emptied. `COLD=1` runs `sudo -n purge` before every run for cold starts; that needs passwordless sudo for `purge`, which the Studio does not have, so no cold numbers here.
- Compression: footprint counts a process's compressed pages at their uncompressed size, RSS does not count them. Per run the bench records the machine's memory pressure level, compressor size, swap used and 1-minute load average (the highest of each over the run), in the samples below.

Read with care:

- Ready is bimodal in both RSCode builds, about 1.1 s or 2.8 s (434858bad42: 1.09 to 2.87, 1.150.0.1: 1.13 to 2.82), so its median moves with how many runs land on the slow side; not traced. CPU time until ready does not move with it (1.32 to 1.37 s, 1.24 to 1.41 s).
- Zed is ahead of RSCode on every memory row in this run: `bun port/tools/bench-check.ts run.tsv <rscode app> zed` fails the 6 memory metrics for both RSCode builds, while every metric is within `port/budgets.json`. The 2026-12-11 run opened the 1.148.0 checkout on a loaded machine (load 9 to 24), where Zed measured 326 MiB peak footprint; this one is not comparable to it.
- 434858bad42 against 1.150.0.1: within the samples' spread on every row; peak footprint 223 against 232 MiB, idle CPU 0.7 against 0.4 %.

Samples (s, %, MiB), in run order:

| metric | RSCode 434858bad42 | RSCode 1.150.0.1 | VS Code 1.150.0 | Zed 1.32.0 |
|---|---|---|---|---|
| window | 0.57 0.51 0.56 0.64 0.57 | 0.56 0.43 0.54 0.61 0.62 | 0.74 0.51 0.72 2.26 0.69 | 0.63 0.69 0.89 0.63 0.66 |
| ready | 2.27 1.09 2.87 1.79 2.29 | 1.13 2.78 2.82 2.28 1.23 | 12.35 11.56 12.23 13.48 11.89 | 2.39 2.41 2.12 2.39 2.41 |
| CPU until ready | 1.34 1.32 1.36 1.37 1.32 | 1.30 1.24 1.37 1.41 1.27 | 9.17 8.96 9.27 9.42 9.12 | 1.87 1.84 2.10 1.88 1.83 |
| idle CPU | 0.7 0.9 0.8 0.3 0.6 | 0.4 0.4 0.3 0.7 0.6 | 0.6 0.7 0.2 0.6 0.8 | 0.4 0.7 0.4 0.7 0.8 |
| peak footprint | 222 226 222 224 223 | 234 226 235 232 224 | 1237 1203 1171 1147 1283 | 161 162 162 165 160 |
| peak RSS | 340 348 343 342 345 | 345 342 343 339 341 | 2070 2024 2014 1981 2055 | 275 277 266 280 276 |
| footprint at 90 s | 200 209 197 210 200 | 208 212 200 205 210 | 720 715 713 716 721 | 146 147 129 147 145 |
| extension host | 76 76 74 75 76 | 74 78 76 73 74 | 111 112 111 111 111 | - |
| RSS at 90 s | 329 331 330 329 329 | 329 329 331 327 326 | 1686 1604 1695 1690 1727 | 224 194 225 225 223 |
| sum of process peak footprints | 364 374 370 369 364 | 374 369 363 368 369 | 1598 1572 1579 1580 1614 | 257 251 298 253 255 |
| sum of process peak RSS | 719 724 733 703 715 | 724 724 718 703 706 | 2603 2570 2560 2551 2608 | 502 478 595 491 498 |
| quit | 0.13 0.14 0.14 0.14 0.14 | 0.14 0.07 0.13 0.14 0.12 | 1.20 0.46 1.28 1.23 0.46 | 0.27 0.34 0.29 0.28 0.28 |
| memory pressure level | 1 1 1 1 1 | 1 1 1 1 1 | 1 1 1 1 1 | 1 1 1 1 1 |
| compressor | 3228 3028 3135 3078 3056 | 3202 2965 3118 3075 3376 | 3087 3082 3053 3071 3358 | 3073 3148 3099 3065 3314 |
| swap used | 0 0 0 0 0 | 0 0 0 0 0 | 0 0 0 0 0 | 0 0 0 0 0 |
| 1-minute load | 4.6 4.7 4.0 5.8 3.7 | 4.8 2.9 4.2 5.5 8.3 | 3.8 3.8 4.0 5.9 5.6 | 3.3 5.0 5.3 5.9 3.9 |

To rerun, on the Studio, with the release app unpacked in `/tmp/bench-rel` and a copy in `/tmp/bench-branch` whose binary and `out-exthost/bootstrap-exthost.js` are the commit's (add `COLD=1` for cold starts):

```
FOLDER=$HOME/Developer/vscode-ref-1.150.0 SETTINGS='{"chat.disableAIFeatures": true}' \
APPS="rscode-branch=/tmp/bench-branch/RSCode.app/Contents/MacOS/rscode;rscode-1.150.0.1=/tmp/bench-rel/RSCode.app/Contents/MacOS/rscode;vscode=\"/Applications/Visual Studio Code.app/Contents/MacOS/Code\" --disable-extension GitHub.copilot-chat;zed=port/tools/bench-zed \"\$BENCH_DATA\" \"\$FOLDER\"" \
port/tools/bench > run.tsv
```

The 2026-12-11 run (rscode/main 21ee1804455 against VS Code 1.150.0 and Zed 1.32.0 on the 1.148.0 checkout), the run against VS Code 1.148.0 with 7f83fce8753 (peak footprint 488 MiB), the earlier memory-only numbers (milestones 1 and 2: an idle empty window, a dev build of the reference) and the snapshot-only numbers before peaks were measured are in this file's git history.
