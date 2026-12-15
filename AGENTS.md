# Lyrune agent guide

## Working on a change

- Start with the module that owns the behavior, its callers, and its tests. Use [the architecture guide](docs/architecture.md) to locate relevant state, task lifetimes, and cross-domain invariants.
- Before implementing, briefly state the intended minimal patch. If a design decision would change architecture or behavior beyond the request, explain the tradeoff and ask first.
- Make the smallest coherent change that solves the task. Edit in place, follow existing patterns, and preserve unrelated code, naming, layout, and formatting.
- Do not add defensive fallbacks, compatibility layers, logging, comments, or configuration unless explicitly requested.
- After implementing, summarize only what changed and what was verified. Name the checks run, flag any relevant gaps, and briefly explain why no new test was needed if none was added.

## Workspace and crate boundaries

- `lyrune` owns GPUI, playback orchestration, queues, preferences, and platform integration. `lyrune-lyrics` parses and aligns lyrics. `lyrune-audio` prepares sources, manages the audio cache, decodes, and plays audio. `lyrune-api` owns QQ Music protocols and login; `lyrune-decrypt` owns QMC audio decryption. Keep GPUI out of these libraries.
- Keep a domain's rules, types, and tests together so a change can be understood and verified locally. Keep protocol, persistence, orchestration, and presentation responsibilities distinct without adding a layer for each.
- Prefer a private module for closely coupled code. Extract a `crates/lyrune-<domain>` crate when it owns an independent capability with a small API and can be built and tested without unrelated dependencies such as GPUI. Identify which dependencies or rebuilds the split avoids.
- Keep dependencies one-way, from the app to domain libraries. Expose only what callers need through selective `pub use`; keep implementation details private. A module entry point can own cohesive logic as well as re-exports.
- Reconsider a split if routine edits would span more crates, require broad public types or conversions, or create a catch-all `common` crate. Neither file length nor crate count is a goal.

## Proportional engineering and zero-cost abstractions

- Reuse existing operations. Add dependencies, wrappers, or interfaces only for correctness or demonstrated duplication, not hypothetical extensions. Name code for its domain responsibility rather than introducing generic service or repository layers.
- Keep simple, single-use logic inline. For a change under ~20 lines, split it only if readability clearly improves. Before extracting a helper, identify two concrete callers or a meaningful invariant, ownership, lifecycle, or testing boundary.
- Similar syntax alone is not shared behavior. Weigh duplication removed against extra parameters, branches, conversions, and indirection. When caller-specific behavior dominates, keep the flows separate and reuse lower-level operations.
- Prefer concrete types and direct control flow. Use enums for closed choices and traits for real polymorphism or a meaningful contract. Weigh static dispatch against compile time and code size from repeated monomorphization.
- Compare abstractions with the direct implementation. Avoid unnecessary allocations, copies, locking, and dynamic dispatch on hot paths. Borrow when practical; use owned snapshots or `Arc` for real lifetime or consistency needs. Do not spread complex lifetimes through an API to avoid a rare copy.
- Measure the affected workload before claiming a speedup. Compare like-for-like builds and inputs; distinguish cold builds, incremental edits, and runtime performance.

## Rust style

- Use Rust 2024 conventions and Lyrune's formatter settings.
- Group imports as standard library, external crates, then local crate imports. Prefer importing the exact items used and use module-level re-exports to keep call sites readable.
- Prefer `let-else`, early returns, `match`, and `if let`/let chains when they make success and failure paths visible. Avoid deeply nested `if` blocks and boolean-heavy control flow.
- Use iterators and combinators when they express the transformation clearly, but do not turn simple imperative state changes into opaque iterator chains. `for`/`while` loops are appropriate for stateful workflows and streaming operations.
- Use `derive` for routine serialization, validation, and small value types. Write manual implementations for actual invariants or conversions.
- When comments or API docs are requested, explain the contract, lifecycle, or non-obvious constraint rather than paraphrasing the code.

## Invariants and errors

- Make invalid states unrepresentable where practical. Use ownership, enums, validated types, `Option`, and `Result` to express constraints. Do not collapse independent states into one enum: recommendations can be loading while the current track is still playing.
- Use `anyhow::Result` for application-level fallible operations, and add context at I/O, database, network, parsing, and task boundaries with `context`/`with_context`.
- Use `bail!` and `ensure!` for local precondition and protocol validation failures. Make messages identify the operation and the relevant value when that information helps the caller diagnose the failure.
- Use a specific error enum when callers need to distinguish variants programmatically; otherwise preserve the error chain rather than flattening it into a string.
- Treat `unwrap`/`expect` as a statement that a condition is impossible or required for startup/static initialization. Use `Result` and explicit handling for runtime failures or user-controlled data.
- Keep user-facing messages distinct from diagnostic context. Preserve language and wording during behavior-preserving refactors.

## Async work and GPUI

- Keep blocking work off async executors with `spawn_blocking` or an equivalent existing boundary. Do not make a synchronous keychain, filesystem, process, or database operation look asynchronous merely by wrapping it in an async function.
- Use the app's shared Tokio runtime for background work and GPUI entity updates for applying results. Keep playback and persistence alive when the window closes to the tray; tie display callbacks to the window.
- Make task ownership explicit. Reject stale results using the existing generation or session checks. Invalidation is not cancellation: use the existing cancellation token or abort the task when work must stop. Dropping a Tokio `JoinHandle` detaches the task.
- Keep GPUI notifications local. Progress and lyric frames should reuse stable layout and caches, not rebuild unrelated controls or pages. Preserve frame limits and cache invalidation on real state changes.

## Protocol and data compatibility

- Keep external API protocol details close to the client/domain module that owns them. Preserve endpoint parameters, headers, identifiers, signing rules, and special-case constants unless the task explicitly changes protocol behavior.
- Validate external data at the boundary. Preserve field precedence, accepted input shapes, and failure and retry behavior. Confirm changes to sentinel values such as empty strings before changing their meaning.
- Treat serialized settings, credentials, cached data, database rows, and migrations as compatibility surfaces. Follow existing `serde(default)`, normalization, versioning, and write-ordering rules.

## Proportional testing

- Add or update a few focused tests only for meaningful behavior or regression risk. Test observable outcomes and invariants the compiler cannot prove, not private helpers or a copy of the implementation.
- Prioritize protocol compatibility, decryption and seek behavior, queue transitions, stale async results, and GPUI cache boundaries. Preserve coverage of past bugs. Merge redundant cases only when the same failure would still be caught; do not optimize for a test count.
- Skip trivial getters, setters, constructors, pass-throughs, formatting, and behavior already covered at a higher level. Reuse existing tests and fixtures instead of adding mocks or traits for a low-value case.
- Colocate focused tests with their domain; use `crates/lyrune/src/app/tests.rs` for cross-view behavior. Prefer concise names such as `test_shuffle_restore` and `test_rc4_chunked_seek`. Use `Result<()>` for fallible async tests when helpful. Keep real-account tests ignored by default.

## Verification

- Start with the narrowest relevant check or test, e.g. `cargo test --locked -p lyrune-decrypt test_rc4_chunked_seek`. For structural changes, establish a baseline first and check the affected package after each meaningful move. Keep moves separate from behavior changes.
- Target the affected package with `cargo check --locked -p <package> --all-targets` or `cargo test --locked -p <package>`. The workspace defaults to `lyrune` only. Check dependent callers when contracts change; reserve `cargo test --locked --workspace` for shared infrastructure, public APIs, or broad behavior.
- For Rust changes, use `cargo clippy --locked -p <package> --all-targets` and `cargo fmt --all -- --check` as appropriate. Review the diff and run `git diff --check`.
- Match validation to the behavior. See [manual checks](docs/architecture.md#验证) for audio devices, real accounts, and desktop interactions. GPUI tests can verify redraw boundaries, not actual frame times.

## Git

- Use `<type>: 中文描述` for commits, with a conventional type such as `feat`, `chore`, `fix`, or `refactor`.
- Use a descriptive `feat/<topic>`, `fix/<topic>`, `refactor/<topic>`, or `chore/<topic>` branch. Before pushing, verify the current branch matches the work.

## Style reference

[amtoaer/bili-sync at `c900777`](https://github.com/amtoaer/bili-sync/tree/c900777e78796653fdfb00421879b6a802d1eedd/crates/bili_sync/src) illustrates domain modules, direct orchestration, task lifetimes, and colocated tests. Treat it as style evidence, not an architecture mandate or a ban on traits, generics, or specific names. Lyrune's own conventions and GPUI constraints take precedence.
