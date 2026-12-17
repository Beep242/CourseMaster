# CourseMaster

Single-user academic operating system: courses, AI syllabus extraction with human review, D2L (Brightspace) `.ics`
calendar import, assignment prioritization, AI study guides/practice tests. Rust workspace (Axum + SQLite) + React/TS
frontend, shipped as one Docker image at `coursemaster.iambeep.com` and as a thin Tauri v2 desktop shell. All AI runs
through the user's own Claude Code CLI (`claude -p`) — no Anthropic API key anywhere.

## Layout

- `crates/academic-core` — models, sqlx/SQLite pool, `repo/*` (one module per table), `migrations/`
- `crates/srs` — SM-2 spaced repetition; `crates/grading` — deterministic answer matching. Both pure like `scheduler`
- `crates/scheduler` — pure prioritization scoring; deliberately no `academic-core` dependency
- `crates/document-engine` — `syllabus_extraction`, `calendar_feed` (D2L ICS), `study_guide`, `practice_test`
- `crates/ai-engine` — `AiProvider` trait + `ClaudeCliProvider` (subprocess); the only AI seam
- `crates/api-server` — Axum API (bin `coursemaster-api`), source of truth, also serves `ui/dist`
- `ui/` — React 18 + Vite + TS; one build used by both the web app and the desktop shell
- `desktop/src-tauri` — thin Tauri shell, no local DB, no local AI, no custom commands

## Commands

```bash
cargo test --workspace                 # README; 32 unit tests, no live claude/DB needed
cargo build --release -p api-server    # what the Dockerfile builds
cd ui && npm run dev                   # vite, port 1430 (strictPort), uses ui/.env.development
cd ui && npm run build                 # tsc -b && vite build -> ui/dist
cargo tauri dev | cargo tauri build    # from desktop/src-tauri; runs the ui npm script itself
```

Local API (DEPLOY.md "Local development"), from `crates/api-server`: `CROSS_APP_JWT_SECRET=... OWNER_EMAIL=...
PORT=8080 STATIC_DIR=../../ui/dist WEB_ALLOWED_ORIGINS=http://localhost:1430 cargo run`. No linter or formatter
is configured (no rustfmt.toml, clippy.toml, or eslint config).

## Architecture notes

- The hosted API is the source of truth: browser and desktop load the *same* bundle and both call it over HTTPS
  — offline desktop was traded away for multi-device access (README).
- `ui/src/api.ts` is a compatibility shim: page components still call Tauri-style `invoke("command_name", {...})`,
  and `resolveRequest`'s switch maps each name to an HTTP method + path. **Adding an endpoint means editing two
  places**: the router in `crates/api-server/src/main.rs` and that switch.
- **No auth middleware.** The router carries no auth layer — each of the 49 handlers takes the `AuthUser`
  extractor (`crates/api-server/src/auth.rs`) as an argument, so a new handler that omits it is public.
  `AuthUser` verifies the HS256 bridge JWT, then 403s any email != `OWNER_EMAIL`.
- Auth: no passwords here. `ui/src/bridgeAuth.ts` POSTs PortFolio's `/api/auth/token?app=coursemaster` (**not**
  `/auth/token` — Auth.js claims that prefix) to trade a session cookie for that JWT; a 401 retries once.
- `ClaudeCliProvider` spawns `claude -p --output-format json` from `AI_SCRATCH_DIR` with `--tools ""`,
  `--strict-mcp-config`, `--setting-sources ""`, a 180s timeout and a $0.50 budget cap, so no stray CLAUDE.md can
  influence it. System prompt and JSON schema go into **stdin, not argv** (cmd.exe re-quoting mangles schema JSON
  on Windows); it also retries `claude.cmd`/`claude.exe` (CreateProcessW does no PATHEXT search).
- That subprocess call writes stdin, drains stdout *and* stderr, and waits for exit **concurrently, inside one
  `timeout`**, then kills the child if it elapses. Writing first and waiting afterwards deadlocks: the write
  blocks once the 64 KiB pipe buffer fills with nothing reading stdout, and that write used to sit outside the
  timeout, so the hang was unbounded. `stdin.shutdown()` is what signals end-of-prompt — without it `claude`
  waits for more input. Oversized prompts are rejected by `AI_MAX_INPUT_CHARS` before the spawn.
- `truncate` (used only when model output fails to parse) steps back to a char boundary. `&s[..max]` panics
  mid-character, and a panic is not contained here: `panic = "abort"`, `tower-http` has no `catch-panic`
  feature so no `CatchPanicLayer` is possible, and this binary also serves `ui/dist` — so one malformed
  response containing maths symbols took the whole site down.
- `extract_structured` returns `ExtractionResponse { value, total_cost_usd }` rather than a bare
  `serde_json::Value`, so a call's cost reaches the caller instead of being dropped.
- Syllabus paste and D2L sync both land in `syllabus_extractions` as **pending**, and
  `repo::syllabus::approve_extraction` is the only code that inserts an `assignments` row — it refuses a
  non-pending extraction or one with no resolvable course. Nothing becomes an assignment without approval.
- D2L import: course identity is the `ou=` org-unit id scraped from the ICS `DESCRIPTION` link, never the UID
  prefix (constant per subscription) or title text; stored on `courses.external_org_unit_id`. Sync tags items
  confidence 0.98 (org-unit) / 0.9 (name guess) / 0.6 (no course), and linking a course afterwards backfills
  that org unit's pending extractions.
- D2L emits one VEVENT per *state change*, suffixing SUMMARY: `Quiz 1 - Available` (opens),
  `Quiz 1 - Availability Ends` (closes), `Quiz 1 - Due`. `calendar_feed::collapse_to_deadlines` drops
  `Available` (an opening, not a deadline) and undated events, then keeps one event per
  `canonical_key(org_unit, suffix-stripped title)`, preferring `Due` > `Availability Ends` > unsuffixed and
  the earlier deadline on a tie. A live 107-event SRU feed collapses to 86 deadlines across 7 courses.
  Stored titles keep no suffix; the raw SUMMARY is preserved in `source_excerpt` for provenance.
- Feed dedup is therefore **two keys**, not one: exact `external_uid` (the same event seen again) *and*
  `canonical_key` (a sibling state-change event of an item already imported — each sibling has its own UID,
  so UID alone re-imports them forever). `repo::syllabus::known_feed_items` returns title + org unit so the
  key is derived identically for stored rows, which is what keeps pre-collapse rows (titles still ending
  ` - Due`) recognised.
- Every D2L timestamp is UTC (`...Z`), so the wall clock must be converted before the date is taken —
  `20260828T035900Z` is 11:59 PM on Aug **27** in Eastern time, and reading it raw filed late-evening work a
  day late. `configured_timezone()` reads `LOCAL_TIMEZONE` (default `America/New_York`); a value without a
  trailing `Z` is a floating local wall clock and is taken as written.
- `ical` 0.11 unfolds continuation lines (space *and* tab) but does **no** RFC 5545 text unescaping, so
  SUMMARY/DESCRIPTION/LOCATION go through `unescape_ics_text` — otherwise `General Chem I (02\, 934)` becomes
  a course name containing literal backslashes.
- Flashcards (0005): `decks` -> `cards`, one deck per card, reaching a course transitively via the nullable
  `decks.course_id` (nullable so an import can land before it is filed). Deliberately *not* built on
  `practice_questions`, which is cascade-owned by one test row and has no timestamps, tags, media or provenance.
  `cards.source_excerpt` is nullable because a hand-written card has no source — and SQLite cannot relax a
  NOT NULL later. `decks.card_count` is computed in the SELECT, not cached: there are no triggers in this
  schema, so a cached count would drift the first time a cascade deleted a card.
- `models::Patch<T>` (= `Option<Option<T>>` + `deserialize_patch`) is used by `DeckUpdate`/`CardUpdate` and
  **differs from the house convention on purpose**. Elsewhere a patch field of `None` means "keep", which can
  never set a nullable column back to NULL; a student editing a generated card has to be able to *delete* a
  wrong explanation. Absent = keep, explicit `null` = clear, value = set.
- `db::connect` sets `journal_mode=WAL` and a 5s `busy_timeout`. WAL means `-wal`/`-shm` files appear beside
  the database — which is why `scripts/restore-db.sh` deletes them during a restore (they describe the database
  being replaced). `connect_in_memory` deliberately does not set it; WAL is meaningless for `:memory:`.
- Study tools: guides use `AiProvider::complete` (Markdown); practice tests use `extract_structured` + a JSON schema, and an attempt is one `answers_json` blob with short answers model-graded.

## Conventions & gotchas

- Migrations are append-only numbered files in `crates/academic-core/migrations`, embedded by `sqlx::migrate!` at
  **compile time** and run by `db::connect` — a new file needs a rebuild, not just a restart; never edit an applied one.
- `ui/dist` is gitignored but is what the Docker image serves. The Tauri shell does **not** bundle it:
  `frontendDist` is the URL `https://coursemaster.iambeep.com`, so the desktop app loads the same deployed
  frontend the browser does. It used to bundle a snapshot, which froze the frontend at build time while the
  API moved on — and since adding an endpoint is a three-place edit (router, `api.ts`'s `resolveRequest`,
  `types.ts`), an installed build silently missed the last two and threw `Unknown command` at runtime, with
  no CI job to catch it. The cost is that the app needs network to open, which was already true in practice
  (no local DB, no local AI). No IPC is involved — this shell defines no custom commands — so the remote
  page needs no elevated access and `dangerousRemoteDomainIpcAccess` stays unset.
  `cargo tauri dev` still runs against the local vite server via `devUrl` + `beforeDevCommand`; there is no
  `beforeBuildCommand` any more because there is no local frontend to build.
- `tauri.conf.json` is schema-validated and rejects unknown top-level keys, so it cannot carry `_comment`
  fields — rationale for a setting goes here instead.
- The Dockerfile builds `-p api-server` and stubs `desktop/src-tauri`'s sources; keep server logic out of the desktop
  crate. `VITE_PORTFOLIO_URL` / `VITE_API_BASE_URL` are baked in at build time (Dockerfile build-args) and must be
  absolute — the same bundle runs inside Tauri, which has no origin to be relative to.
- Required env vars (names only, values live in an uncommitted `.env`): `CROSS_APP_JWT_SECRET` (must byte-match
  PortFolio's), `OWNER_EMAIL`, `CLAUDE_CODE_OAUTH_TOKEN` in prod. Optional: `CROSS_APP_JWT_ISSUER`, `CROSS_APP_JWT_AUDIENCE`,
  `WEB_ALLOWED_ORIGINS` (an entry that fails to parse is dropped silently), `CLAUDE_MODEL`, `PORT`, `SQLITE_PATH`, `AI_SCRATCH_DIR`, `STATIC_DIR`,
  `LOCAL_TIMEZONE` (IANA name used to turn a feed's UTC deadlines into local dates; default `America/New_York`,
  and an unparseable value silently falls back to that rather than failing a sync),
  `AI_TIMEOUT_SECS` (default 180), `AI_MAX_BUDGET_USD` (default 0.50), `AI_MAX_INPUT_CHARS` (default 240000,
  checked on the composed prompt *before* spawning), `MAX_REQUEST_BYTES` (default 8 MiB). The four tuning knobs
  go through `env_parsed`, which warns and falls back on an unparseable value rather than refusing to boot —
  unlike the required secrets, which `expect` and so halt startup deliberately.
- Do not rebind the prod container to `127.0.0.1:8080` — Caddy reaches it via `host.docker.internal` from the
  bridge network; a loopback-only bind causes a silent 502.
- Pushing to `main` triggers `build-and-push.yml` (GHCR push + SSH restart on the VPS): a push to main is a
  production deploy. It has **two jobs** — "Build and push" can go green while "Deploy to VPS" fails, so
  confirm the container actually restarted (`docker inspect ... RestartCount`/`Created`) rather than trusting
  the run. A container still showing `Up 4 weeks` after a push means no migration in it applied. The 0005
  deploy failed exactly this way: `docker compose pull` returned `error from registry: denied` for a *public*
  image, because the VPS still had an expired `ghcr.io` entry in `/root/.docker/config.json` and Docker sends
  a stored credential rather than falling back to anonymous. `docker logout ghcr.io` fixed it — see DEPLOY.md. `data/coursemaster.db` is local dev only (`*.db` is gitignored).

## Exam predictor

- "Exam Predictor" is a tab in `CourseDetail` (`ui/src/pages/ExamPredictor.tsx`). Engine: `document-engine/src/exam_predictor.rs`
  (`extract_structured`, like practice tests); storage: migration `0009_exam_predictions.sql`, one JSON blob per run.
- Signals: the course's syllabi + pasted notes + pasted past exams; practice-attempt weak topics only shape `study_tip`.
  `normalize` enforces the contract the model can't be trusted with: likelihood clamped, topics sorted, and **confidence
  capped at "medium" unless notes or past exams were supplied**. Every topic carries a `basis` so the UI can show why.
