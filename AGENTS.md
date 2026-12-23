# Agent instructions

## Three-layer delivery model

Every non-trivial change should be evaluated at three levels:

1. **Engineering system** — repository environment, coding-tooling tiers, deterministic tests, agent conventions, dependency/source contracts, and reproducible evidence.
2. **Speech capability** — reuse `audio-analysis` and `nlp-stack` for generic audio/NLP observations; keep stuttering-specific interpretation, fusion, personalization, and product policy in this repository.
3. **Product and performance** — preserve a useful speaking workflow and collect latency/runtime evidence for work that can affect realtime or post-session analysis.

A feature is not complete merely because it compiles. Prefer changes whose correctness and performance can be measured by deterministic tests, corpus benchmarks, or profiler scenarios.

## Repository boundaries

- `packages/shared` owns the domain types, the reduced fallback analysis, speaker matching, the engine and model catalog (`transcriptionModels.json`, also compiled into the Rust worker) and the default compute server address. Its `index.ts` only exports; modules inside the package import each other directly. Apps import these and never redeclare them; `apps/web/src/types.ts` holds only types no other package uses.
- `packages/compute-client` owns the processing policy: which server speech content may go to, and with what consent.
- Settings are read once per app: `apps/server/src/config.ts` (environment), `apps/web/src/app/config.ts` (`VITE_STUTTER_*`), `apps/mobile/src/config.ts` (`EXPO_PUBLIC_STUTTER_*`). Document a new one in `README.md`.
- Treat `apps/desktop/src-tauri` as the Rust application boundary; keep product-specific speech and fluency behavior here.
- Ordinary cross-repository implementation is source-first. Run `bash scripts/source-deps activate` when work needs current audio, NLP, or foundation source.
- Exact revisions in `.coding-tooling.source-deps.json` are implementation evidence. Do not publish crates, bump versions, or start a release train merely to unblock feature work.
- The committed Cargo package coordinates remain the distribution contract. Deactivate source mode and verify registry-only resolution only for an explicitly assigned release/distribution task.
- While any declared capability coordinate is not yet published, the committed `Cargo.lock` is only the last distribution snapshot and is allowed to lag the source graph. Do not publish packages or hand-edit the lock to make feature development look registry-complete; regenerate and verify it during the explicit release cutover once every required coordinate exists.
- Inside that crate: `speech_analysis` is the detector (`transcript`, `acoustics`, `statistics`, `report`), `speech_pipeline` adds the observations its events cite, `analysis_stream` is the incremental run with exact batch parity, `capture` measures audio quality, `speakers` owns voiceprints and `transcription` runs the engines. `lib.rs` holds the Tauri commands.
- Benchmarks are binaries (`src/bin/stutter-eval`, `asr-eval`, `workflow-bench`, `profile-speech-analysis`). They call the library and hold their own tests; the library contains no benchmark code, and no file is compiled twice through `#[path]`.
- `text_analysis_transcription` runs the external Whisper commands. Do not turn it into a published package.
- Prefer current capability owners: `audio-analysis` for audio/transcription runtime, `nlp-stack` for text analysis/transcript contracts, and `moenarch-foundation` for neutral media/error contracts.
- Update exact source pins when a reviewed upstream source head changes; never replace them with moving branches or permanent sibling paths.
- Keep the migration bounded to this application plus immediate capability owners. If a task needs a wider dependency closure, treat that as an architecture boundary problem rather than a reason to publish everything.

## Validation

- Use `.repository-environment.toml` and `scripts/codex-environment.sh` as the environment-v1 contract.
- Use `.coding-tooling.json` as the semantic validation-tier contract. Hosted workflows are adapters; they do not own validation semantics.
- Use `coding-tooling pr integrate` for PR integration. When the candidate declares `cargo.localOnly = true`, coding-tooling owns exact source activation, `source-development` environment certification, temporary source-mode Cargo resolution, distribution-state restoration, and the selected validation tier before merge.
- `bun run benchmark:stutter`, `benchmark:asr:contract` and `cargo test --bin workflow-bench` run the benchmark tests; `bun run test:rust` runs all of them. Rust tests need active sources (`bash scripts/source-deps activate`) and do not run in hosted CI.
- Keep fast checks deterministic and cheap. Put corpus evaluation and runtime profiling in explicit benchmark/performance tiers rather than making every edit pay the full cost.
