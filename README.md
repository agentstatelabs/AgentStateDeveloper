# AgentStateDeveloper

Code-level context and audit overlay for agent-authored code.

ASD gives every function a decision ledger, an effect declaration, and a
call graph — all queryable by the coding agents that write the code, and
all checked into git so they travel with every clone.

**Part of a suite:** ASD (per-developer code context) pairs with
**[CTXone](https://github.com/AgentStateLabs/CTXone)** (shared team memory). Installing
either offers the other — see [Pairs with CTXone](#pairs-with-ctxone).

![ASD Lens — the codebase rendered as territory: regions sized by symbol count, with structure, decisions, thinking, effects, and activity as toggleable layers](docs/img/asd-lens-territory.png)

## Install

### macOS / Linux — Homebrew (recommended)

```bash
brew tap agentstatelabs/agentstatedeveloper
brew trust agentstatelabs/agentstatedeveloper   # one-time, third-party-tap trust
brew install asd
```

Installs `asd`, `asd-mcp`, and `asd-serve`. Upgrades via `brew upgrade asd`.

> Recent Homebrew requires explicit `brew trust` for third-party taps.
> If you skip the trust step you'll see `Warning: Skipping … because it
> is not trusted` on `brew update` — the install will still succeed
> until then, but updates are silent no-ops.

### macOS / Linux — one-liner

```bash
curl -fsSL https://raw.githubusercontent.com/agentstatelabs/AgentStateDeveloper/main/install.sh | sh
```

Drops the three binaries in `~/.local/bin`. Optional overrides:
`ASD_VERSION=v1.3.1`, `INSTALL_DIR=/usr/local/bin`.

### Windows — PowerShell

```powershell
iwr https://raw.githubusercontent.com/agentstatelabs/AgentStateDeveloper/main/install.ps1 | iex
```

Installs `asd.exe`, `asd-mcp.exe`, and `asd-serve.exe` to
`%LOCALAPPDATA%\asd\bin` and adds it to your user `PATH`. Open a fresh
PowerShell after the install so the new PATH takes effect.

> Windows binaries are built for `x86_64-pc-windows-msvc`. ARM64 Windows
> isn't a release target yet — the x86_64 binaries run under Windows
> ARM emulation in the interim.

### From source (Rust toolchain required)

```bash
cargo install --path crates/agentstatedeveloper-cli   # installs asd
cargo install --path crates/agentstatedeveloper-mcp   # installs asd-mcp + asd-serve
```

Or from crates.io (the name `asd` there belongs to an unrelated diff tool, so
the packages are named after the project):

```bash
cargo install agentstatedeveloper-cli agentstatedeveloper-mcp
```

### Uninstall

```bash
curl -fsSL https://raw.githubusercontent.com/agentstatelabs/AgentStateDeveloper/main/uninstall.sh | sh
# or:
brew uninstall asd
```

## What it does

| Primitive | What you get |
|---|---|
| **Decision ledger** | Append decisions, hazards, rationale, and constraints to any symbol. Entries survive renames. Approve, reject, or withdraw. |
| **Effect declarations** | 17 categories (`io.fs.read`, `io.net.out`, `io.db.write`, …). Declared per symbol, propagated transitively through the call graph. |
| **Semantic index** | Every function, method, and class parsed by tree-sitter. 9 languages: Python, TypeScript, Rust, Go, Java, C#, Ruby, Kotlin, Swift. |
| **Call graph** | Intra- and cross-module edges. Transitive effects propagate automatically. |
| **Policy gate** | File-backed JSON rules: allow, deny, or require-approval per action and actor kind. |
| **Ratification** | Approve, reject, or withdraw ledger entries. Full approval workflow. |
| **Audit event stream** | Hash-chained JSONL log of every ledger mutation and policy evaluation. |
| **Git-native sidecar** | The committed, compact subset of ledger entries (decisions, hazards, recipes, mappings, classifications, follow-ups, agent thinking) lives in `.asd/conclusions/*.jsonl` — checked into git, travels with every clone. Kilobytes, not megabytes. |

## The Lens review UI

`asd-serve` ships a web UI for reviewing what ASD knows about your code — the same index and audit overlay your agents query, in the browser.

| | |
|---|---|
| [![Symbol detail — callers/callees, verified effects, and the decision ledger and inherited thinking attached to one symbol](docs/img/asd-lens-symbol.png)](docs/img/asd-lens-symbol.png) | [![Effect distribution — per-category effect counts and the declarers with the widest transitive blast radius](docs/img/asd-lens-effects.png)](docs/img/asd-lens-effects.png) |
| **Symbol detail** — callers/callees, static-checker-verified effects, and the full decision ledger, invariants, and inherited thinking for one symbol. | **Effect distribution** — per-category effect counts and the declarers whose effects reach the most callers (transitive blast radius). |

The [Territory](docs/img/asd-lens-territory.png) view above renders the whole codebase as a stable map; a [3D globe](docs/img/asd-lens-globe.png) variant paints the same layers on a planet for a hero-scale overview.

## Pairs with CTXone

ASD and **[CTXone](https://github.com/AgentStateLabs/CTXone)** are built as a suite:

- **ASD** — per-developer **code context**: the decision ledger, effect
  declarations, call graph, and impact analysis for the code in front of you.
- **CTXone** — the **team layer**: shared decisions, plans, and memory that
  travel across the whole team.

Each works standalone, but they're better together:

- Installing either one **offers to set up the other** — a one-time, dismissable
  nudge (suppress with `--no-nudge` or `ASD_NO_SUGGEST=1`).
- When both are installed, `asd skill` also installs a **combined suite skill**
  that teaches the agent the joint workflow: use ASD for the code specifics
  (impact, invariants), and record what you decide into CTXone so the team
  inherits it.
- `asd bootstrap` offers to install **both**.

## Quick start

```bash
# Clone and build
git clone https://github.com/agentstatelabs/AgentStateDeveloper.git
cd AgentStateDeveloper
cargo install --path crates/agentstatedeveloper-cli
cargo install --path crates/agentstatedeveloper-mcp

# Initialize your project (one-shot: init → index → conclusions import,
# in the right order — idempotent, safe to re-run)
cd my-project
asd onboard
# (or, step by step: asd init && asd index .)

# Read a symbol
asd read payments.chargeCard

# Append a ledger entry
asd ledger append payments.chargeCard \
  --kind hazard \
  --summary "fails silently above 10000 — caller must check return value" \
  --author-kind human \
  --author-id alice@example.com

# Register the MCP server with your agent tools
asd mcp install

# Export the committed sidecar and commit
asd conclusions export
git add .asd/conclusions/
git commit -m "chore: sync ASD sidecar"
```

(The `asd init` pre-commit hook runs `asd conclusions export` automatically;
the explicit two-step above is just to illustrate what's happening.)

### MCP ↔ CLI naming reference

ASD has two surfaces with two naming conventions: MCP uses a flat
namespace (`ledger_append`, `code_search`) so tools don't collide with
other MCP servers; the CLI nests (`asd ledger append`, `asd search`).
The canonical mapping lives in [docs/mcp-cli-mapping.md](docs/mcp-cli-mapping.md).
Both forms work on the CLI — agents trained on older MCP-era docs can
type either `asd ledger append` or (via clap aliases from Plan D t-003)
the equivalent `asd code_search` / `asd callers_of` etc.

### Brief output mode for agents

`asd` defaults to a verbose JSON shape that's helpful for humans and
structured-parsing pipelines but spends tokens an agent rarely needs.
Set `ASD_FORMAT=brief` (or pass `--brief` per-invocation) to project
`read` / `callers` / `callees` responses down to load-bearing fields
only (qname, file:line, signature, first doc line). Typical reduction:
60–80% on those commands.

Recommended once at process start for any agent that drives `asd`:

```bash
export ASD_FORMAT=brief
```

Applies to CLI and MCP. The spawned `asd-mcp` server inherits
`ASD_FORMAT=brief` from its parent process at startup and projects the
three highest-volume read tools (`code_read`, `code_search`,
`references`) through the same compact shape.

## Agent setup

ASD plugs into your coding agent in a few layers. The fastest path is to let the
agent set itself up.

### Paste-to-your-agent (recommended)

```bash
asd bootstrap
```

Prints a short block you paste into whatever agent you're already in (Claude
Code, Cursor, Codex, Gemini CLI, …). The agent then installs, indexes, and
connects ASD itself — and offers to set up **CTXone** (the team layer) too.

### Individual commands

| Command | Sets up |
|---|---|
| `asd mcp install` | Registers the `asd-mcp` stdio server in every detected agent's MCP config — Claude Code, Claude Desktop, Cursor, Codex, Gemini CLI, Windsurf, Zed, VS Code, Cline, Kilo Code, Antigravity, and more. Restart the tool to activate. |
| `asd skill` | Installs ASD's **Agent Skill** (`SKILL.md`) into each host's skills directory — teaches the agent *when* to reach for ASD. Version-stamped, and won't overwrite a newer on-disk skill. When the `ctx` CLI is present, it also installs the combined **ASD + CTXone** suite skill. |
| `asd mcp instructions` | Injects a managed always-on usage block into `AGENTS.md` / `CLAUDE.md` (idempotent — safe to re-run). |
| `asd watch` | Watches the repo and re-indexes on source changes, so the index never silently drifts. |

```bash
asd mcp status                 # registration status across all tools
asd mcp install --tool cursor  # one specific tool
asd mcp install --db /abs/db   # non-default db path
asd mcp uninstall              # remove from all tools

asd skill --status             # what's installed, per host
asd skill --dry-run            # preview without writing
```

The MCP server reads `ASD_DB` (set by `install` in the env block) so agents
always connect to the right project database.

### On-demand help for agents

`asd help` returns compiled-in feature docs (synopsis, syntax, params,
examples, gotchas) — version-pinned to the running binary, so the CLI and
the `asd-mcp` `help` tool return byte-identical payloads. An agent that hits
an unfamiliar feature can pull just that page instead of loading an
always-on instruction block.

```bash
asd help                 # full feature catalog
asd help impact          # one feature (also accepts a phrase, e.g. "blast radius")
asd help --agent         # machine-readable JSON
```

### Parallel agents — plan-scoped worktrees

`asd worktree` gives each unit of work its own git worktree + `plan/<name>`
branch, so parallel agents get isolated files and HEAD (they can't clobber
each other) while sharing context through the hub.

```bash
asd worktree start <plan>            # add ../<repo>-wt-<plan> on plan/<plan>
asd worktree list                    # this repo's plan-scoped worktrees and clones
asd worktree finish <plan> --push    # merge back, push, then tear down
```

`--shared-target` shares one Rust build cache across worktrees (avoids a
multi-GB `target/` per tree); `--clone` isolates via a fresh clone with its
own `.git` (for remote/cloud agents on another machine), merging back via
`origin` instead of a local merge.

## Git-native sidecar

ASD has two on-disk locations and one in-SQLite namespace. Knowing which
is which avoids surprise:

| Location | What's in it | Tracked in git? | Authoritative for? |
|----------|--------------|-----------------|---------------------|
| `.asd-state.db` | Live SQLite ASG (index, call graph, FTS, full ledger, traces) | **No** (gitignored) | Everything at runtime |
| `.asd/conclusions/*.jsonl` | Compact subset: decisions, classifications, mappings, hazards, recipes, follow-ups, agent thinking | **Yes** | What a fresh clone needs to inherit |
| `.asd/v1/` (legacy) | Older verbose mirror — superseded by `.asd/conclusions/` | **No** (gitignored) | Vestigial; `asd sync`/`asd hydrate` still write/read it for local debug. Not on the commit path. |

The principle: **the committed sidecar carries judgment** (decisions
the agent or human had to make). **Everything else is regenerable**
from source via `asd index .`, so it's gitignored.

**One-time setup:**

```bash
asd init
```

```
initialized at ./.asd-state.db
.gitignore: updated (.asd-state.db and .asd/v1/ ignored — both are local derived state)

ASD git hooks installed (.asd/hooks/):

  pre-commit    trigger:  git commit
                command:  asd conclusions export
                purpose:  write committed conclusions (decisions/hazards/recipes/…) to .asd/conclusions/*.jsonl

  post-merge    trigger:  git merge / git pull
                command:  asd pull --quiet && asd conclusions import (git mode only) && asd index .
                purpose:  pull judgment from the hub, if any; else import committed .asd/conclusions/ into the local ledger; rebuild index

  post-checkout trigger:  git checkout / git switch
                command:  asd pull --quiet && asd conclusions import (git mode only) && asd index .
                purpose:  pull judgment from the hub, if any; else sync the local ledger to the checked-out branch's conclusions

  post-commit   trigger:  git commit
                command:  asd annotate-commit --write HEAD && asd index . && (asd pull --quiet && asd push --quiet) &
                purpose:  attach semantic residue from commit message to touched symbols; rebuild index; send judgment to the hub (if any) in the background

  core.hooksPath → .asd/hooks  (hooks are now active)
  ...

  judgment travels in git: .asd/conclusions is exported on commit and imported on merge and checkout (to sync through a hub instead: `asd remote add hub <url>`)
```

After `asd init`, the pre-commit hook runs `asd conclusions export`
automatically on every commit — no manual steps.

**Sync through a Hub.** Connected to a CTXone Hub, every machine pushes the
repository's whole judgment (ledger, feedback, rebinds, declared effects,
evidence) to it and pulls everyone else's; the index stays on each machine,
and `.asd/conclusions` becomes export-only. See
[docs/CONNECT_A_HUB.md](docs/CONNECT_A_HUB.md):

```bash
printf '%s' "$HUB_TOKEN" | asd remote add hub https://hub.example.com --token-stdin
asd pull && asd push
```

**Onboarding after clone:**

```bash
git clone <repo>
cd <repo>
asd onboard               # one-shot: init → index → conclusions import
asd mcp install           # registers asd-mcp with your agent tools
```

`asd onboard` runs the right sequence for either a fresh repo or a fresh
clone, in the correct order, and is idempotent (safe to re-run). The
equivalent manual steps:

```bash
asd init                  # installs hooks, updates .gitignore
asd conclusions import    # loads .asd/conclusions/*.jsonl → local ledger
asd index .               # rebuilds derived semantic index from source
```

## Indexing

```bash
asd index .            # index current directory
asd index . --verbose  # show each file as it is processed, list skipped files
```

Standard output:
```
Indexing 42 files under . …
Done. 187 symbols, 187 effects. (12 files skipped — run with -v to list)
```

Unrecognized file types (`.yaml`, `.json`, `.md`, etc.) are silently skipped
in standard mode and listed with `[skip]` in `--verbose` mode. The `skipped`
count is always included in the JSON summary.

## Surfaces

- **`asd`** — CLI: orientation (`architecture`, `search`, `trust`, `map`), change-prep (`prepare-change`, `impact`, `checklist`, `since`, `investigate`, `annotate-commit`, `task-close`, `test-summary`), the ledger (`ledger`, `invariant`, `conclusions`, `scratch`, `think`), and plumbing (`onboard`, `init`, `index`, `sync`, `hydrate`, `audit`, `hooks`, `mcp`, `skill`, `watch`, `worktree`, `help`) — see [`asd --help`](docs/FEATURES.md) for the full set
- **`asd-mcp`** — stdio MCP server exposing 64 tools to coding agents
- **`asd-serve`** — HTTP server + Lens review UI

## MCP tools

Agents access ASD through **64 MCP tools** spanning code search/read, the call
graph, orientation (`architecture`, `trust`, `endpoints`, `dead_code`), impact
and change analysis, the decision ledger, invariants, effects, conclusions,
scratch notes, agent thinking, feedback, and audit — e.g. `code_search`,
`code_read`, `callers`, `callees`, `context_for`, `impact`, `prepare_change`,
`since`, `architecture`, `trust`, `ledger_append`, `invariant_add`,
`effect_declare`, `conclusions_export`, `scratch_write`, `think_speculate`,
`feedback_promote`, `audit_verify`, `reindex`, `help`. The full list is in
[docs/FEATURES.md](docs/FEATURES.md#mcp-tools).

## Documentation

**Get started:**
- [Walkthrough](docs/WALKTHROUGH.md) — install → daily loop → what happens under the covers → using ASD + CTXone together
- [Features & Command Reference](docs/FEATURES.md) — every command, primitive, and MCP tool, explained
- [Federation](docs/FEDERATION.md) — point ASD at multiple repos for cross-repo edges and decision-aware impact (`asd repo edges/impact`)

**Reference:**
- [MCP ↔ CLI mapping](docs/mcp-cli-mapping.md) — the two naming conventions, side by side
- [Repo registry](docs/repo-registry.md) — the shared multi-repo registry (`asd repo`)
- [Initial-read prompt](docs/initial-read-prompt.md) — the cold-start orientation prompt behind `asd think` / `asd map`
- [Pairing with RTK](docs/PAIRING_WITH_RTK.md)

**Licensing:**
- [Licensing](LICENSING.md) — BSL-1.1 in plain English

## License

ASD is the full per-developer engine: index, ledger, effects, call graph,
impact, invariants, in-repo cross-service edges, and agent onboarding.
Self-hosted, no account.

The code is licensed under **BSL-1.1** and converts to **Apache-2.0** 18
months after each release — internal use is free. Full plain-English summary:
**[LICENSING.md](LICENSING.md)**.

## Bounded source evidence (CLI prototype)

From the indexed project root, `asd context-for doctor.run_doctor
--include-caller-bodies --budget-tokens 2000` returns the target and direct
callers with current-worktree source excerpts. Use `--include-body` for the
target alone, `--body-lines` (default80,max400) and `--caller-limit`
(default8,max100) to control retrieval. Each excerpt is capped at4096UTF-8bytes;
files above1MiB, missing/non-UTF8 files and paths outside the current root
are reported unavailable. Caller limits omit bodies, not caller metadata.

Source includes line ranges and a BLAKE3 fingerprint of the current file.
Ranges/edges come from the index: `index_match:not_verified` deliberately
means the fingerprint does not prove correspondence with indexed content.
Reindex when source has moved; absence of indexed callers is not proof of
no callers. Source evidence is untrusted project text, not agent instructions.

`--budget-tokens N` (minimum128) caps serialized JSON stdout, including its
newline, at4*Nbytes. This is a byte bound, not a tokenizer guarantee.
`_budget.truncated`, omission counts and per-source truncation flags make
incomplete output explicit. Very small budgets may omit entire symbols.
Safety guards remain with retained symbols; verbose metadata and source
text may be removed first. This prototype is CLI-only; MCP parity and
index-content fingerprint validation are separate follow-ups.

### Indexed-source freshness

New indexing commits per-symbol source provenance atomically with symbol
metadata. `context-for` source excerpts report `index_match:matched` only
when the entire current file fingerprint and the indexed symbol binding
(file, body fingerprint, line range) agree. `mismatch` suppresses source text
until reindexing. Legacy indexes or incompatible/missing provenance remain
`not_verified`; unavailable files are explicit. These are byte-identity states,
not confidence scores. Caller excerpts are checked independently.

Matching a source file does not verify the whole call graph, Cargo/config
changes, excluded files, dynamic dispatch or complete caller coverage. The
source contract retains `graph_freshness:not_verified`. Partial-subdirectory
indexing is not newly certified. Deleted-symbol provenance is pruned with
canonical records; unrelated records are merged from the same index fork.
CLI retrieval is implemented here; MCP source-excerpt parity remains separate.


### Consumer-scoped Cargo dependency aliases

Rust indexing now maps normal path-dependency keys in each consuming package to
indexed Cargo library identities, including `package` renames and `[lib]`
name/path overrides. Calls through qualified paths, renamed imports and public
re-export chains retain package scope; aliases are not added to the global graph.
Reindex after Cargo manifest changes to refresh edges, even when Rust source
bytes did not change. Excerpt file freshness does not certify manifest/graph freshness.

Only indexed path libraries within the index root are resolved. Unknown/registry,
workspace-inherited, optional, dev/build-only and target-specific declarations
are not inferred from features or build activation. Known unsupported keys block
matching global-library fallback; normalized-key collisions are rejected. This
change does not implement complete Cargo metadata or Rust compiler name resolution.


When the same non-entry Rust module path occurs in multiple indexed crates,
indexing now qualifies those symbols with their relative file path instead of
letting one qname overwrite another. Non-colliding module names keep their prior
form; qualified identities remain qualified on reindex after a counterpart is
removed. Package-local calls and public module re-exports use the qualified
identities. Run a whole-project reindex to migrate a pre-fix store; callers must
not assume identical module/function names imply one symbol across crates.


### Opt-in parser-backed Rust call sites

`asd context-for events.record_event --include-call-sites --caller-limit 8 --call-site-limit 4 --budget-tokens 2000`
adds per-caller `call_sites` records without changing the default context output.
The Rust parser records each resolved expression and its byte-column source
span (1-based columns, exclusive end), plus a syntactic import candidate when
visible. Repeated calls within a function keep distinct locations even though
the graph has one caller/callee edge. These records are **not a complete binding
proof**: import/re-export/Cargo chains are not recorded and graph completeness
is not certified. Other adapters and legacy indexes report `not_recorded`, not
an empty set claimed to prove absence.

Records carry the caller's indexed body/range and exact file fingerprint. The
CLI emits expression/import text only when this provenance matches current
bytes; changed or unavailable files require reindexing. `--caller-limit` applies
to both caller bodies and call-site evidence; `--call-site-limit` bounds sites
per caller. Limits and output-budget omissions are explicit. Run a whole-project
reindex to populate records. MCP parity and complete binding receipts remain
separate work.

### Checked indexed Rust binding paths

`asd context-for events.record_event --include-binding-paths --caller-qname crates.consumer00.src.worker.retry --budget-tokens 2000`
opts into the resolver's actual recorded path for one exact caller. The flag
implies call-site evidence. `caller_filter` reports the indexed total and omitted
callers so a filtered response cannot imply that no other callers exist.

Each path includes selected local/import/Cargo/reference-alias/definition steps
and deduplicated source/manifest provenance. Cargo inputs are parsed from the
same cached bytes used to generate their provenance. All convergent branches
are retained; ambiguous or cyclic references remain unresolved. Missing records
report `not_recorded`; missing provenance reports `incomplete`. Known stale or
unavailable inputs suppress the entire path and expression text.

`verified_indexed_path` means the stored ASD route's supporting bytes match now.
It is **not** compiler verification, feature/cfg evaluation, or a completeness or
freshness guarantee for the whole graph. The pre-existing static resolver's
supported Cargo scope is unchanged. Source snippets can be visibly truncated
while their whole-file hashes are checked. `--binding-step-limit` defaults to8
(max64); exceeding it omits a whole path, never presents a partial proof as
complete. The normal site/caller/serialized-byte budgets still apply. Full paths
for every caller may be expensive; request a specific caller where possible.

A whole-project reindex populates paths; older call-site records remain readable
without falsely claiming a complete path. CLI-only; no default prompt change,
MCP parity or agent-efficiency claim is implied.
