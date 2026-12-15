# Relax

> [!WARNING]
> **Experimental, and not affiliated with Rust.** Relax, its compiler and its JIT included, is not affiliated with or endorsed by the Rust project or the Rust Foundation. It is an AI-generated re-implementation of the Rust programming language, designed to minimise latency for LLMs working with Rust code, and should be viewed only as an experimental developer tool. Rust is a trademark of the Rust Foundation.
>
> **It does not inherit Rust's safety guarantees automatically.** rustc's checks, and the memory safety they give safe code, hold under Relax only as far as Relax reimplements them correctly. Relax can contain any number of bugs at runtime, and a bug in Relax can make a correct program, safe code included, misbehave or crash.
>
> Relax is for development iteration: running, testing and live-editing your program while you work on it. Build anything you release with Rust itself: `cargo build --release` with rustc. So far it has been tested mostly in Makepad's own edit-run loop and only lightly on other projects, so expect rough edges elsewhere and please report them.

### Run Rust code without the wait.

**rustc builds your program, then you run it. Relax runs your program while it builds it.**

Relax is a live compiler and JIT runtime for Rust, written in Rust. It runs a Cargo package straight
from source, with no rustc, LLVM or linker in the loop: it compiles each function when it is first
called, optimises the hot ones while the program runs, and patches your edits into the running process.

## Relax vs cargo and rustc

| | cargo + rustc | **Relax** |
| --- | --- | --- |
| **Large 3D game, clean checkout → first frame** | ~3 min build, then start | **11 s** straight from source on an M4 MacBook (**~16× faster** to first frame) |
| **Same game, second run → first frame** | start the built binary | **1.15 s** warm on an M4 MacBook, nothing recompiled (**7.0× faster** first launch after `relax check` via unified front cache) |
| **Small app → first frame** | build it first | **3.7 s** cold, **0.41 s** warm (M4 MacBook) |
| **Change one function in a running program** | rebuild, relink, restart: state lost | **patched in live** (~0.2–3.6 s median): state kept |
| **Save a file → 92 tests re-run** | rebuild & link the test binary first | **2.2 s** after the save |
| **Incremental type and borrow check** | `cargo check` (**1.59 s** on `makepad-widgets-core` leaf edits) | `relax check` (**0.93 s — 1.71× faster**; **0.87 s** on `makepad-app-wm` leaf edits; **0.71 s** on `relax-compiler` dep edits); a run type-checks each function lazily and borrow-checks in the background |
| **Speed of optimised code** | 1.00× (`cargo --release`) | **Ahead of or at parity with `rustc -O` on unannotated Rust** (2026-12-01, strict IEEE-754, 36/36 bit-exact): **0.987× arm64 / 1.001× x64** across all 36 kernels (**0.949× arm64 / 0.973× x64** on legacy-30); **0.855× x64 (1.17× faster than stock `--release` across 8 real-world workloads, 7/8 faster) / 1.038× arm64**; UI `layout_widgets` **0.911× x64 (1.10× faster than `-C target-cpu=native`) / 1.006× arm64**; up to **4.7×–14.1× faster than `rustc -O`** on opt-in `#[relax_api::simd(fast)]` safe Rust |
| **On-disk cache (`makepad-fab` check + run)** | multi-GB `target/` artefacts | **unified `target/relax`**: `front_run` **784 MB** macOS / **805 MB** Linux (cut **−51.5%** by unifying check+run caches and another **−370 MB** via LZ4-HC + compact tokens) |
| **Needs** | rustc, LLVM, a linker | **one Rust library**: ~440k lines, 0 crates.io dependencies |

Code generation for x86-64 and AArch64; from a fresh clone the repository
builds and its tests pass on Linux x86-64 and macOS arm64. Windows isn't tested.

## The tradeoffs

- **Some workloads still trail LLVM.** Overall unannotated Relax O3 now matches or beats `rustc -O` on the 36-kernel suite (**0.987×** arm64, **1.001×** x64) and beats stock `cargo build --release` on 7 of 8 refreshed real-world workloads on x64 (**0.855×** geomean; **1.038×** arm64), while a handful of codegen-heavy workloads still trail `-C target-cpu=native` (e.g. 3D `model_build` at **1.25×** x64 / **1.34×** arm64, `sdf_dual_contour` at **1.35× / 1.33×**, and arm64 `match_tokens` at **1.78×**): see [Optimised code vs LLVM](#optimised-code-vs-llvm) and [where LLVM still wins](#where-llvm-still-wins).
- **More memory than a native binary.** The compiler, its caches and every code version it publishes share your program's process, and JIT code is append-only. `relax inspect <pid> memory` shows the split, `code` the growth. Recent memory work eliminated the burst-arena leak (`372 MB → 0`), routed transient inference types through thread-local scratch interners (`−854 MiB` cold check RSS on `makepad-fab`), bounded O3 prep memos (`makepad-fab --ahead` cold peak `12.96 → 7.50 GB`, idle `3.15 GB` on 16 GB Apple Silicon), and shrunk `target/relax` dramatically (`hello`: ~120–190 MB; `makepad-fab` `front_run`: `784–805 MB`).
- **`relax check` cold runs still trail `cargo check`.** Incremental edits now beat `cargo check` on
  `makepad-widgets-core` (**0.93 s** vs **1.59 s** on leaf edits — 1.71× faster, with 10,629/11,901 body
  verdicts and unchanged item checks replayed; **0.82 s** on dep edits; **0.71 s**, 6.1× faster, on
  `relax-compiler` dep edits), while cold checks still take longer and use more memory than `cargo check`.
  We're continuing to cut cold check latency and RSS.
- **Not every crate runs yet.** [libs/relax/KNOWN_GAPS.md](libs/relax/KNOWN_GAPS.md) lists the open
  gaps, each with a repro.
- **Not every edit patches live.** Function bodies do. A changed struct layout, import, trait or impl
  header, or macro waits for a restart, which Relax offers: `relax inspect <pid> session relaunch`.
- **The borrow checker runs beside the program.** A run type-checks each function before it runs and
  borrow-checks in the background; `relax run --check-first` waits for the borrow checker instead.
- **Not Rust's guarantees.** Relax is an AI-generated re-implementation, not rustc, and is not affiliated with the Rust project. Safe Rust is only as safe under Relax as Relax's own checks and code generation are correct, and a bug there can break a correct program at runtime.
- **Not a release build.** Relax is for the edit-run loop. Ship what `cargo build --release` builds.
  So far it has been tested mostly in Makepad's own edit-run loop and only lightly on other projects, so expect rough edges elsewhere and please report them.

## What you get from a JIT

`relax run` prints a `relax-remote: pid <pid>` line. Every command below except `run` and `test` is
`relax inspect <pid> <command>`, a question the running program answers while it runs.

| | What it does | Command |
| --- | --- | --- |
| **Hot patching, state kept** | Save a file: the changed functions are rechecked, recompiled and swapped into the running program. A call into code that doesn't compile waits until an edit fixes it. | `relax run <package>` |
| **Tests on save** | Keeps the tests warm and re-runs the ones that entered the functions you changed. | `relax test --live <package>` |
| **Pause on panic** | A panic parks its thread with the stack intact: up to 10 minutes at a terminal, 2 s when nothing is attached. Read its locals, evaluate Rust in its frame, then let it unwind, or rerun a `restartable` function from its entry. | `panics`, `locals panic=P1`, `eval <expr>`, `resume P1 panic` |
| **Breakpoints, no debugger** | A hit parks the thread at the call with its stack intact. | `break <file>:<line>`, `locals break=K1`, `continue` |
| **Hangs explained** | Deadlock, blocked, busy or idle: the verdict, the wait chain and the stacks of the threads in it. | `why-hung` |
| **Profiling** | Samples JIT and native frames: CPU per thread, the top functions with their hottest line, a call tree with each frame's tier, folded stacks for flame graphs. | `prof s=3`, `prof view=tree`, `why-slow` |
| **Flight recorder** | Always on, in bounded memory: the last minutes of threads, waits, compiles and events, saved by itself on a panic, a fault or a hitch over 1 s. | `rec save` |
| **Memory and leaks** | Where the memory is (RSS by kind, malloc in use and held free, Relax's own share), and the program's heap by allocation stack, with leak candidates between snapshots. Heap tracking runs on Linux x86-64 and macOS arm64 only. | `memory`, `heap start`, `heap snap a`, `heap diff a now` |

`relax inspect <pid> help` lists the rest, among them `asm <fn> vs=rustc` (the JIT's machine code
beside rustc's), `count <fn>` (exact call counts) and `counters` (hardware counters).

## Try it

From a fresh clone, build `relax` and run a new package through the JIT:

```sh
git clone https://github.com/makepad/relax
cargo build --release --manifest-path relax/Cargo.toml -p relax-runner --bin relax

cargo new hello
cd hello
../relax/target/release/relax run --quiet hello    # run main under the JIT
../relax/target/release/relax test hello           # run its #[test] fns
../relax/target/release/relax check hello          # type- and borrow-check only
```

Run `relax` in the package's folder and give it the package's name, not a path. It reads Relax's std
from the checkout it was built in, so keep the `relax` folder where it is.

`relax test` runs no rustc, so the target holds no rustc-format `.rlib` or `.rmeta` of the crate: a test
that hands the crate's `.rlib` to an external rustc needs `cargo build --lib` first.

Measured from a fresh clone: building `relax` took 53 s on a 16-core x86-64 Linux box and 78 s on a
10-core arm64 Mac with cargo held to 4 jobs. The first `relax run` of `hello` took 0.24 s and 0.97 s,
the next ones 0.01 to 0.07 s. Relax keeps what it compiles in the package's `target/relax`
(`relax clean` removes it), so each new package starts cold.

**Network.** A package with no dependencies, like `hello`, needs none. For a crates.io dependency Relax
takes the package from `~/.cargo`'s registry when it is there, and otherwise downloads it from
crates.io itself, checked against the index's SHA-256. With `RELAX_OFFLINE=1` or cargo's
`CARGO_NET_OFFLINE` it never downloads. `relax fetch <git-url>` (`tools/run/runner/src/fetch.rs`)
stores a git repository as one file under `~/.relax`.

---

## What it took: a new toolchain for Rust code

Relax isn't a wrapper around rustc or a plugin for LLVM. It replaces both, and the parts of Cargo and
the linker in between, with one Rust library.

| The job | In the usual toolchain | **In Relax** |
| --- | --- | --- |
| Lex, parse and expand macros, `macro_rules!` and procedural | rustc | **relax-lex, relax-front** |
| Resolve names, solve traits, infer types, check borrows, evaluate constants | rustc | **relax-types** |
| Optimise: inlining, folding, loops, ranges | rustc's MIR passes + LLVM | **relax-codegen** (O1 and O3) |
| Allocate registers, emit x86-64 and AArch64 machine code | LLVM | **relax-backend** |
| Link and load | the system linker and loader | **relax-compiler**, straight into executable memory |
| Read manifests and resolve the crate graph | Cargo | **relax-base** |
| Build `core`, `alloc` and `std` | shipped prebuilt | **compiled from source by Relax** (134k lines) |

| | cargo + rustc | **Relax** |
| --- | --- | --- |
| **Compiling** | Whole crates, ahead of time. | **One function at a time, when it is first called.** Hot functions move up in the background: interpreter → O1 → O3. `#[relax(O2)]` / `#[relax(O3)]` ask for a level ahead of time; under rustc the attribute does nothing. |
| **Caching** | Incremental artefacts that can go stale. | **Every result keyed by the hashes of its inputs**: a hit is what a fresh compile would produce, so there's no `cargo clean`. |
| **Procedural macros** | Built as native dylibs, then loaded. | **Run natively when they match a linked build, otherwise on the JIT.** |
| **Native code** | Everything is native. | **Crates that must stay native (OS layers, GPU, audio) export an interface with `#[relax_api]`**, which JIT code calls through the C ABI. |

## How Makepad uses Relax

**Relax comes from the [Makepad](https://github.com/makepad/makepad) project. `makepad run` and its
tooling live in Makepad's repository, not in this one; this section describes how Makepad uses Relax.**

`makepad` is Relax's runner plus a Makepad host. A UI app started with `makepad run <package>` gets:

| | What the app gets | Command |
| --- | --- | --- |
| **No native build** | Its window opens at once with the build's progress; the app's first window takes it over. | `makepad run <package>` |
| **Save to patch** | Edits patch into the running app; its state and windows stay. | on by default |
| **Restart in place** | An edit that can't patch (a type's layout, an import, a trait or impl header, a macro) shows "Update ready" on the caption's JIT ring. A click restarts the app in the same process and window, with its state (`AppMain::restart_state`) and window frames; unsaved work can hold it back (`AppMain::can_restart`). | `session relaunch` |
| **Errors in the window** | Compile errors and edits the borrow checker refuses show over the app, with file and line. After a crash the window stays and offers Restart once the sources change. | `session view open` |
| **Fix a panic, then retry** | A panic pauses the app and the ring says "Paused on a panic"; a click shows the message and where. On the UI thread, fix the code, save, and `retry` reruns the event with the new code. | `panics`, `locals panic=P1`, `resume P1 retry` |
| **See the code** | Each function's code versions, O3 remarks, machine code beside rustc's, and the flight recorder. | `versions <fn>`, `remarks <fn>`, `asm <fn> vs=rustc`, `rec save` |
| **Drive the UI** | The app's remote control shares Relax's inspect socket (same user, nothing on the network). | `ui find q=<text>`, `ui act node=<id> press`, `grab` |

Commands other than `makepad run` go to `makepad inspect <app>`. Across a day of Makepad's agent lanes,
an edit was patched 3.6 s (median) after it reached the machine, 86 s at p90 on a cold JIT or cache.

## Built for AI agents

An AI agent can't feel a slow build, but it pays for every one in tokens, wall-clock and lost context.
[Makepad](https://github.com/makepad/makepad) builds its apps with many AI agents working in parallel,
and its dev hub, **devhub**, keeps each agent's app or test run alive under Relax on a warm machine.

| An agent's iteration | With cargo + rustc | **With Relax + devhub** |
| --- | --- | --- |
| **Edit reaches the program** | rebuild and relink: minutes on a large app | **shipped in 0.1 s, patched in 3.6 s** (medians) |
| **Test verdict** | rebuild the test binary, then run | **92 tests back 2.2 s after the save** |
| **See the UI** | rebuild, relaunch, navigate back | **a frame of the live app, grabbed as a PNG** |
| **New worker** | cold build | **starts warm**: every machine keeps a warm cache at the tip |

In practice nine agent lanes run side by side, devhub handles more than 300 build and test jobs an
hour, and dozens of changes land every day, each checked under Relax before it merges.

## Opt-in JIT hints (`#[relax_api::...]`)

Because Relax controls the full stack from syntax tree to machine code, `libs/relax_api` exposes
compile-time-validated hint attributes (e.g. `#[relax_api::simd(fast)]`, `#[relax_api::devirt]`,
`#[relax_api::pure]`, `#[relax_api::cold_stub]`, `#[relax_api::specialize(..)]`,
`#[relax_api::escape_free]`). Under standard `rustc` and `cargo`, every hint expands to a zero-cost
no-op so code stays 100% standard Rust.

The first active hint pass, **`#[relax_api::simd(fast)]`** (2026-11-30), unlocks associative f32/f64
SIMD reductions (sum, dot product, and conditional min/max/bounding-box scans) with up to four
independent vector accumulators (zero stack spills in the hot loop), hardware FMA contraction (`fmla`
on arm64, `vfmadd231` on x86-64 when `avx && fma` are present), branchless `FMin`/`FMax`/`clamp`, and
constant reciprocal division on pure safe Rust loops while leaving unannotated code 100% strict
IEEE-754 bit-exact.

Drained steady-state time per 4,096-element call (identical safe Rust source compiled by both
`rustc -O` and Relax O3, 2026-11-30):

| Safe-Rust kernel (`#[relax_api::simd(fast)]`) | arm64 `rustc -O` | arm64 Relax O3 | arm64 speedup | x64 `rustc -O` | x64 Relax O3 | x64 speedup |
| --- | --: | --: | --: | --: | --: | --: |
| `min_f32` (conditional min) | 1.980 µs | **0.266 µs** | **7.46×** | 1.722 µs | **0.122 µs** | **14.07×** |
| `minmax_f32` (bounding box) | 2.477 µs | **0.521 µs** | **4.75×** | 2.748 µs | **0.225 µs** | **12.24×** |
| `sum_sq_f32` | 2.049 µs | **0.213 µs** | **9.61×** | 2.538 µs | **0.213 µs** | **11.89×** |
| `dot_f32` | 2.080 µs | **0.227 µs** | **9.14×** | 2.569 µs | **0.248 µs** | **10.37×** |
| `dot_f64` | 2.152 µs | **0.461 µs** | **4.67×** | 2.556 µs | **0.514 µs** | **4.98×** |
| `max_f64` (`best.max(x)`) | 0.517 µs | **0.517 µs** | **1.00×** | 0.219 µs | **0.253 µs** | **0.86×** |

## Optimised code vs LLVM

All figures below measure **unannotated standard Rust** (strict IEEE-754, zero hints, 100% checksum parity with `rustc -O`) in steady state after tier-up, timed on drained boxes as time under Relax over time under `rustc --release` (**lower is faster, `< 1.00×` beats `rustc -O`**).

### Headline scorecard (2026-12-01)

| Suite (unannotated Rust, `1.00×` = `rustc --release`) | Linux x86-64 | macOS arm64 | Takeaway |
| --- | --: | --: | --- |
| **36-kernel suite (`bench_rt`, all-36 geomean)** | **1.001×** | **0.987×** | **Ahead of `rustc -O` on arm64**, dead even on x64 (36/36 bit-exact) |
| **30-kernel suite (`legacy-30` geomean)** | **0.973×** | **0.949×** | **2.8% faster** on x64, **5.4% faster** on arm64 |
| **8 real-world workloads vs stock `--release`** | **0.855×** | **1.038×** | **1.17× faster than stock `--release` on x64** (7 of 8 faster!) |
| **Opt-in `#[relax_api::simd(fast)]` (6 safe-Rust kernels)** | **4.98×–14.07× faster** | **4.67×–9.61× faster** | Associative FP SIMD reductions (opt-in) |

### Refreshed real-world workloads (2026-11-12 → 2026-12-01)

**Against stock `cargo build --release`** (drained 3-round medians, 2026-12-01):

| Real-world workload | x64 (2026-11-12 → **now**) | x64 vs `rustc` | arm64 (2026-11-12 → **now**) | arm64 vs `rustc` |
| --- | --: | --: | --: | --: |
| Rigid-body physics (`box3d_physics`) | 0.43× → **0.393×** | **2.55× faster** | 1.30× → **1.142×** | 0.88× |
| HTML parse (`html_parse`) | 1.06× → **0.756×** | **1.32× faster** | 1.04× → **0.830×** | **1.20× faster** |
| Rust source tokenizer (`rust_tokenize`) | 1.06× → **0.890×** | **1.12× faster** | 1.20× → **1.024×** | 0.98× |
| PNG decode (`png_decode`) | 1.21× → **0.945×** | **1.06× faster** | 1.32× → **1.349×** | 0.74× |
| Brotli decode (`brotli_decode`) | 1.29× → **0.972×** | **1.03× faster** | 1.27× → **0.906×** | **1.10× faster** |
| Vector map tile decode (`maps_tile_decode`) | 1.06× → **0.981×** | **1.02× faster** | 1.01× → **0.937×** | **1.07× faster** |
| Script VM evaluation (`splash_eval`) | 1.11× → **0.995×** | **1.01× faster** | 1.12× → **1.078×** | 0.93× |
| Markdown parse (`markdown_parse`) | 1.39× → **1.199×** | 0.83× | 1.54× → **1.126×** | 0.89× |
| **Geomean (8 refreshed workloads)** | **0.98× → 0.855×** | **1.17× faster** | **1.21× → 1.038×** | **0.96×** |

**Against native-CPU `cargo build --release` (`-C target-cpu=native`)** (drained 3-round medians, 2026-12-01):

| Real-world app workload | x64 vs native (2026-11-12 → **now**) | arm64 vs native (2026-11-12 → **now**) |
| --- | --: | --: |
| HTML parse (`html_parse`) | 0.89× → **0.789× (1.27× faster)** | 1.11× → **0.843× (1.19× faster)** |
| Widget tree layout (`layout_widgets`) | 1.49× → **0.911× (1.10× faster)** | 1.74× → **1.006×** |
| Vector map tile decode (`maps_tile_decode`) | 1.06× → **0.986× (1.01× faster)** | 0.99× → **1.041×** |
| Solid geometry booleans (`csg_boolean`) | 1.25× → **1.050×** | 1.12× → **0.906× (1.10× faster)** |
| Markdown parse (`markdown_parse`) | 1.31× → **1.176×** | 1.56× → **1.118×** |
| 3D model build (`model_build`) | 2.04× → **1.245×** | 1.92× → **1.340×** |

### Full 36-kernel suite (`bench_rt`, 2026-12-01)

Sorted by best Relax/LLVM ratio (3-round drained medians, 36/36 checksums bit-exact against `rustc -O`; `[new-6]` marks the six larger kernels added after the original 30):

<details>
<summary>Show all 36 kernels (macOS arm64 geomean <strong>0.987×</strong>, Linux x86-64 geomean <strong>1.001×</strong>)</summary>

| Kernel | Linux x86-64 (`Relax / LLVM`) | macOS arm64 (`Relax / LLVM`) |
| --- | --: | --: |
| `splash_vm` | **0.239×** | **0.345×** |
| `sum_slice` | **0.937×** | **0.265×** |
| `vec_push` | **0.705×** | **0.475×** |
| `dyn_trait` | **0.559×** | **0.573×** |
| `iter_chain` | **0.663×** | 1.193× |
| `parse_ints` | **0.773×** | **0.706×** |
| `adler32` | 1.027× | **0.712×** |
| `statics_loop` | 1.085× | **0.732×** |
| `hashmap` | **0.744×** | **0.862×** |
| `det_explog` | **0.961×** | **0.873×** |
| `det_trig` | 1.023× | **0.903×** |
| `closures` | 1.244× | **0.926×** |
| `audio_dsp_synth` `[new-6]` | **0.961×** | 1.237× |
| `sort_ints` | **0.987×** | 1.024× |
| `bounds_idx` | 1.090× | **0.996×** |
| `hash_bytes` | 1.029× | **1.000×** |
| `rc_refcell` | 1.009× | 1.507× |
| `f32_simd` | 1.081× | 1.012× |
| `sparse_lu_newton` `[new-6]` | 1.176× | 1.016× |
| `match_tokens` | 1.029× | 1.783× |
| `hash_check` | 1.257× | 1.039× |
| `inflate` | 1.058× | 1.041× |
| `layout` | 1.057× | 1.137× |
| `deflate` | 1.069× | 1.100× |
| `crdt_log_fold` `[new-6]` | 1.071× | 1.210× |
| `shape` | 1.216× | 1.077× |
| `llm_logits` | 1.153× | 1.086× |
| `ui_draw_batch` `[new-6]` | 1.183× | 1.120× |
| `vec_extend` | 1.157× | 1.391× |
| `glyph_cache` | 1.186× | 1.166× |
| `sort_by_key` | 1.205× | 1.253× |
| `json_ast_walk` `[new-6]` | 1.219× | 1.327× |
| `statics_calls` | 1.225× | 1.665× |
| `struct_copy` | 1.290× | 1.533× |
| `vec_step` | 1.388× | 1.304× |
| `sdf_dual_contour` `[new-6]` | 1.350× | 1.325× |
| **Geomean (`legacy-30`)** | **0.973×** | **0.949×** |
| **Geomean (`new-6`)** | **1.153×** | **1.201×** |
| **Geomean (`all-36`)** | **1.001×** | **0.987×** |

</details>

### Where LLVM still wins

While Relax now matches or beats `rustc -O` across the 36-kernel suite and beats stock `--release` on 7 of 8 refreshed real-world workloads on x64, LLVM still leads on several codegen-heavy patterns — notably `model_build` (**1.25×** x64 / **1.34×** arm64 vs native), `sdf_dual_contour` (**1.35× / 1.33×**), `vec_step` (**1.39× / 1.30×**), `struct_copy` (**1.29× / 1.53×**), and arm64 `match_tokens` (**1.78×**), `statics_calls` (**1.67×**) and `rc_refcell` (**1.51×**).

<details>
<summary>Historical baseline: original 21-workload table (2026-11-12, before the Nov–Dec optimisation wave)</summary>

| Workload | x64 vs stock | x64 vs native | arm64 vs stock | arm64 vs native |
| --- | --: | --: | --: | --: |
| Text shaping and glyph rasterisation | 1.36× | 1.38× | 1.33× | 1.31× |
| Signed-distance-field glyph generation | 1.31× | 1.45× | 1.26× | 1.26× |
| DEFLATE decode | 1.20× | 1.19× | 1.26× | 1.25× |
| ZIP archive read | 1.22× | 1.26× | 1.11× | 1.10× |
| PNG decode | 1.21× | 1.25× | 1.32× | 1.32× |
| Brotli decode | 1.29× | 1.26× | 1.27× | 1.28× |
| Vector map tile decode | 1.06× | 1.06× | 1.01× | 0.99× |
| Widget tree layout | 1.54× | 1.49× | 1.75× | 1.74× |
| LLM decode host path | 1.12× | 0.91× | 0.87× | 1.05× |
| Rust source tokenizer | 1.06× | 1.06× | 1.20× | 1.21× |
| Markdown parse | 1.39× | 1.31× | 1.54× | 1.56× |
| HTML parse | 1.06× | 0.89× | 1.04× | 1.11× |
| Physical piano model audio | 1.22× | 1.25× | 1.44× | 1.44× |
| Ogg Vorbis audio decode | 1.20× | 1.20× | 1.24× | 1.27× |
| Game audio mixer | 1.03× | 1.16× | 1.17× | 1.18× |
| Script VM evaluation | 1.11× | 1.09× | 1.12× | 1.13× |
| Solid geometry (CSG) booleans | 1.20× | 1.25× | 1.11× | 1.12× |
| Rigid-body physics | 0.43× | 1.38× | 1.30× | 1.32× |
| Game simulation tick | 0.60× | 1.26× | 1.25× | 1.25× |
| Level walk (navigation grid and walker tours) | 0.87× | 0.87× | 0.91× | 0.91× |
| 3D model build | 2.00× | 2.04× | 1.91× | 1.92× |
| **Geomean (21, 2026-11-12)** | **1.12×** | **1.22×** | **1.24×** | **1.25×** |

</details>

### Recent engineering wins (2026-11-30 – 2026-12-01)

Verified drained A/B measurements across runtime, compile speed, `relax check` latency, memory, and disk cache (all 36/36 unannotated kernel and app checksums bit-exact against native `rustc -O`):

- **Unannotated runtime kernels & real apps (no hints, strict IEEE-754):**
  - **Branchless chained `if_convert` with proven-safe speculative loads (`J24`, 2026-12-01):** Collapses multi-key lexicographic comparison chains (derived `Ord` / tuple sorts), cutting `ui_draw_batch` quicksort branches `117 → 49` (0 data-dependent branches in both partition loops) for **−23.5% on arm64 (`1.463× → 1.120×` LLVM)** and **−14.7% on x64 (`1.387× → 1.183×` LLVM)**, moving **arm64 all-36 geomean to `0.9865×` LLVM** with `0` `+checkra` failures.
  - **Direct arm64 FP/V128 lane moves (`dup`/`fmov`/`ins`), 128-bit `adds`/`adc` & single-`mul` carry chains, and redundant `sxtw` folding (`J18`):** **`sdf_dual_contour` −6.7% on arm64 (`1.548× → 1.444×` LLVM; now `1.325×`)**; `Dyadic::mul` loop carries cut `8 → 4` insts on arm64 (`csg_boolean` **`0.906×` arm64 / `1.050×` x64**).
  - **Zero-deopt live 4-slot polymorphic `CallInd` IC devirtualization & guarded inlining (`SP-1`, automatic on unannotated `dyn Trait` & `fn` pointers, zero deopt machinery, full `catch_unwind` + hot-reload invalidation):** **`dyn_trait` `0.559×` x64 (1.79× faster than `rustc -O`)** and **`0.573×` arm64 (1.75× faster than `rustc -O`)**.
  - **Pointer-null-guarded `zip(iter_mut, iter)` vectorisation, strict-IEEE `f32x4`/`f64x2` SLP accumulators, explicit `FMulAdd` maps & unannotated 32/64-bit integer reductions (`J14`):** **`f32_simd` 4.37× faster on x64 (`4.78× → 1.08×` LLVM)** and **1.98× faster on arm64 (`1.96× → 1.01×` LLVM)**; unannotated **`dot_i32` 11.2× faster**, **`xor_u32` 16.6× faster (1.02× LLVM)**, **`mul_add_map` 3.91× faster** (512/512 FMA NaN triples bit-exact).
  - **Strict-IEEE `f64x2`/`f32x4` `FCmp`+`Sel` SLP packing (`J17`), slot-base folding (`J15`), dominance-proven stack address sharing (`J16`), x86-64 `movbe` load fusion & cold-block sinking:** cut `sdf_dual_contour` **−22% combined**, real-app Linux `layout_widgets` to **`0.911×` native (1.10× faster)**, `model_build` from **`2.04× → 1.245×` x64 / `1.92× → 1.340×` arm64**, and `struct_copy` **−6.9% x64**.
- **JIT compile speed, regalloc & memory (`M1`–`M6`):**
  - **Scratch interners (`M3`/`M3b`) & burst-arena leak fix (`M2`):** Burst-arena fragmentation on `makepad-fab` **`372 MB → 0.0 MB`** (`0` survivors across 88,956 live jobs); cold `makepad check makepad-fab` inference-var types **`2.18M (83.3 MB) → 100 (0.0 MB)`**, `Types + Lists + Regions` **`921.4 → 266.4 MB` (−71.1%)**, OS max RSS **`−854 MiB` combined**, cold check wall time **−18.7%**.
  - **Bounded O3 prep memos, early check settle & `--ahead` disk persistence (`M1`/`M4`/`M6`):** On 16 GB Apple Silicon, `makepad-fab --ahead` cold peak RSS dropped **`12.96 → 7.50 GB`** (idle **`3.15 GB`**, idle prep memos `0.0 MB`) and `--ahead` cold drain sped up **−30.5%** (`ahead_o3_yields` `1,011 → 6`).
  - **Dense CSR regalloc & backend pass acceleration (`M5`) + `PrepShared` + `passes.rs`:** Backend codegen CPU **−17%**, `opt` CPU **−13.6%**, `passes.rs` **−29%**, `PrepShared` prep CPU **−47%** (hit rate `3% → 52%`), retained RIR memory **−17%** (`−110 MB`).
- **On-disk cache (`Cache Phase 5a` + `5b-1` + `graph/3` + `5b-2`):**
  - Unified `check` + `run` front/collected caches + sprawl fixes (`5a`): cut clean `makepad-fab` check+launch cache **−51.5%** (`2,843 → 1,381 MB` macOS, `2,923 → 1,419 MB` Linux), sped up first launch after `check` **7.0×** with **−3.39 GB** peak RSS, and cut cold launch time **−28%** with **−40.8%** RSS.
  - Compact `collected_graph` (`5b-1` + `graph/3`): **−43.5%** (`215 → 122 MB` macOS, `222 → 126 MB` Linux) plus another **−12 MB** via deduplicated `MappedDefinitions`.
  - Disk-deferred `S_SRC` (LZ4-HC + immutable registry `S_SRC_DISK`) & lossless compact `S_TOKS` (`5b-2`): cut `makepad-fab` `front_run` another **−31.4%** (`1,142 → 784 MB` macOS, `1,172 → 805 MB` Linux; `S_SRC + S_TOKS` **`464 → 97 MB`, 4.79× smaller**).
- **`relax check` incremental latency (16-thread Linux x64, median of 3; 9 for `widgets-core` leaf edit):**
  - `relax-compiler` dep edit: **4.30 s → 0.71 s** (**6.1× faster**, 36× less CPU, −64% RSS); leaf edit **2.71 s → 2.31 s**; workspace cold **10.47 s → 9.74 s**
  - `makepad-widgets-core` dep edit: **3.04 s → 0.82 s** (**3.7× faster**); leaf edit: **1.79 s → 0.928 s** (**1.71× faster than `cargo check`'s 1.59 s**, −73% CPU, Peak RSS `655 → 618 MB`)
  - `makepad-app-wm` leaf edit: **1.25 s → 0.873 s** (Peak RSS `749 → 723 MB`); workspace cold **14.29 s → 12.94 s**

**Methodology.** x64: drained 8-core desktop CPU, Linux; arm64: drained Apple Silicon laptop, macOS. Stock is `cargo build --release` for a generic CPU; native is `--release` with `-C target-cpu=native`. Relax is timed in its default mode, in steady state after tier-up (median of 3 rounds, bit-exact checksum verification on every workload). Relax always compiles for the host CPU it runs on, so native is the like-for-like column.

**Where the remaining gap comes from**, from instruction-level comparisons of the same functions in one 3D-print slicer run (extra instructions rather than stalls: 1.26× the instructions cost 1.15× the cycles):

| Cause | Extra instructions (slicer run) |
| --- | --- |
| Compares kept as bool registers and recomputed | ~25 G |
| Register copies (two-address form, coalescing misses) | ~23 G |
| Stack traffic: loop state kept in stack slots; 12 allocatable registers against rustc's 15 | ~22 G |
| Extra loop-control and check branches, invariant tests left inside loops | ~13 G |
| Loads not folded into compares, i128 arithmetic, rematerialised constants, smaller items | ~33 G |
| Runtime outside the generated code (memcpy, allocator wrappers, TLS access, stubs) | ~40 G |
| Loop vectorisation, SLP, and multi-block unrolling (actively expanding coverage) | remaining numeric-kernel gap |

Inlining isn't a cause: Relax inlines more than rustc does. Every row is a work item.

Relax is for development iteration: release builds use rustc.

## Architecture

Relax owns the whole pipeline, from source bytes to executable memory, in one process. It is a stack
of layers, each its own crate, building only on the ones below; the layers compile in parallel, and a
change in an upper layer never rebuilds the ones below.

| Crate | Path | Role | In the rustc world |
| --- | --- | --- | --- |
| `relax-lex` | `libs/relax/lex` | The lexer and token model for Rust (every edition), and the one procedural macros see. | the lexer and `proc_macro` |
| `relax-base` | `libs/relax/base` | Hashing, memory accounting and arenas, the syntax tree, `cfg`, manifests, the git read path and source mounts. | parts of Cargo and rustc's shared infrastructure |
| `relax-session` | `libs/relax/session` | The inputs of a compilation and their stable hashes: the keys every cache is built on. | the session and incremental keys |
| `relax-front` | `libs/relax/front` | Parsing, the crate graph, name resolution and macro expansion. | parser, resolver, macro expansion |
| `relax-types` | `libs/relax/types` | Types, impls, type checking, layouts, constant evaluation and the borrow checker. | type checker, borrow checker, const eval |
| `relax-codegen` | `libs/relax/codegen` | The middle end on RIR (Relax IR): the O1 and O3 optimisers and the threaded interpreter. | MIR optimisations and LLVM's optimiser |
| `relax-backend` | `libs/relax/backend` | Register allocation, x86-64 and AArch64 machine code, the C ABI planner and executable memory. | LLVM's code generator and the linker |
| `relax-compiler` | `libs/relax/compiler` | The JIT runtime and std: lazy compilation, tiering, live edits, caches, the proc-macro host, the test runner and `relax inspect`. | Cargo, the rustc driver, the test harness and the OS loader |
| `relax-native-macros` | `libs/relax/native_macros` | Natively linked procedural macros, checked against their source. | proc-macro dylibs |
| attribute | `libs/relax/attr` | `#[relax(O2)]` / `#[relax(O3)]`: the optimisation-level attribute; a no-op under rustc. | `opt-level` per profile |
| `relax_api` | `libs/relax_api` | `#[relax_api]`: the interface a native crate offers to JIT code, and per-thread heap routing. | (no equivalent: everything is native) |

**A function's life.** Before `main`, the program's own crates are type-checked. The first call of a
function compiles it (interpreter or O1); while it is hot, it is recompiled at O3 in the background and
swapped in. When you save a change to it, Relax rechecks what changed, recompiles it and publishes the
new code; the old code stays valid, and the next call runs the new function.

**Design rules.** *Never stale:* every cached result is keyed by the hashes of its inputs. *Code only
grows:* published machine code is never freed or rewritten while it can still be on a stack, so a swap
is safe where a native hot-reload hack isn't. *Lazy by default:* Relax compiles what you call, not
everything you might. *Inspectable:* every phase reports what it's doing, so a stall can be explained
from its record.

## Repository layout

```
Cargo.toml                              the workspace
libs/relax/
  lex/ base/ session/ front/ types/     front end and type system
  codegen/ backend/                     middle end and machine code
  compiler/                             runtime, std (compiler/std), 96 end-to-end test packages
  attr/ native_macros/                  #[relax(..)] and native proc macros
  KNOWN_GAPS.md                         what isn't supported yet
libs/relax_api/                         #[relax_api] and per-thread heap routing
tools/run/runner/                       relax, the command-line runner
libs/ platform/ tools/ widgets/         the small support crates Relax links: token model,
                                        serialisation, remote inspection, profiling, and the
                                        native proc macros it checks against their source
```

The compiler is the `relax_compiler` library (`cargo build --release -p relax-compiler`); `relax`
(`tools/run/runner`) is its command-line runner. Building it needs a stable Rust toolchain and nothing
from crates.io.

## License

MIT, see [LICENSE](LICENSE). The std sources Relax compiles carry their own notices; see
`libs/relax/compiler/std/CREDITS.md` and the license files beside them.
