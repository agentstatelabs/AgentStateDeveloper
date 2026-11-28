# Connect a repository to a Hub

Without a Hub, a repository's judgment travels in git: the pre-commit hook
exports `.asd/conclusions/*.jsonl` and the merge and checkout hooks import it.
That carries only part of it (no feedback, rebinds, declared effects or
evidence) and rides on whichever branch you have checked out.

Connected to a Hub, each machine pushes the repository's judgment to the Hub
and pulls everyone else's, whole, with AgentStateGraph's sync. The code index
never leaves the machine: each one keeps indexing its own checkout.

## What goes to the Hub, and what stays here

| | Where it is |
|---|---|
| Judgment: ledger entries, feedback verdicts, rebinds, declared effects, runtime and test evidence, edge evidence, what each judged symbol is | **On the Hub**, on the repository's `judgment` ref. `asd push` sends it; `asd pull` brings it back |
| The repository's endpoints (its contract manifest) | **On the Hub**, on its `contracts` ref, replaced by each push, so the Hub can match contracts across repositories ([FEDERATION.md](FEDERATION.md#through-a-hub)) |
| The index, code, inferred effects, scratch, raw traces | **Here**, on the local ref, which AgentStateGraph refuses to push |
| `.asd/conclusions/*.jsonl` | **In git**, still exported on every commit, so judgment shows up in review. No longer imported (see [The git sidecar](#the-git-sidecar)) |
| The Hub's token | **In the OS keychain**, or an environment variable. Never in the store or the repository |

A repository is identified on the Hub by its store id: its normalized `origin`
URL (or `ASD_REPO_ID`). Every clone, on any machine, under any directory
name, is the same repository there.

## Before you start

- **A CTXone Hub, v1.4.0 or later, that serves sync** (`ctxone-hub --http --serve-sync`), behind
  a token and HTTPS. It keeps ASD judgment in a store of its own beside your
  memory, served at `/asd/sync/v1/<store>`. See CTXone's
  `docs/CONNECT_A_HUB.md` and `docs/DEPLOYMENT.md`.
- **Your token for it**, the same one `ctx` uses.
- **asd 1.5.0 or later on each machine**, and a store in the repository
  (`asd init`, or `asd index .`).

## Connect

From the repository:

```bash
printf '%s' "$HUB_TOKEN" | asd remote add hub https://hub.example.com --token-stdin
asd pull
asd push
asd status
```

- **The URL** is the Hub's address. A CTXone Hub serves ASD judgment below it
  at `/asd`, which `asd remote add` adds when the URL has no path of its own.
- **The store** is `me` unless you say otherwise: the store your token
  reaches. `--store <tenant>` names it, and a token for another store gets a
  403.
- **The token** goes to the macOS Keychain, the Windows Credential Manager,
  or on Linux the Secret Service through libsecret's `secret-tool`, filed
  under the Hub's URL. Every repository you connect to the same Hub uses it,
  so the next one needs no `--token-stdin`. Where there's no keychain (CI, a
  headless box), name an environment variable instead:
  `asd remote add hub https://hub.example.com --token-env HUB_TOKEN`.
- **`asd remote add`** keeps the remote in the repository's store, reaches the
  Hub once and says whether it answered (`reachable`, and the `error` if
  not), and rewrites the git hooks `asd init` installed so they sync.

`asd remote list` shows the store's remotes and where each one's token comes
from, never the token.

## Day to day

The git hooks keep the Hub in step:

- **After a commit**, in the background, they pull and then push. A commit
  never waits on the Hub, and if it can't be reached the next sync catches up.
- **After a merge or a checkout**, they pull before they rebuild the index.
  They give up on an unreachable Hub after 30 seconds.

`asd status` shows the remote and where this store's judgment stands against
it, as the last pull or push left it:

```text
  sync:     judgment syncs through hub `hub` (https://hub.example.com/asd): ...
  hub:      hub → https://hub.example.com/asd (store me, token from the macOS Keychain)
  judgment: ahead (ahead 2, behind 0, as of the last pull or push)
```

`asd status --json` has the same as `judgment_sync` and `hub`.

## Several machines, and conflicts

- **The first pull joins.** Each store made its own `judgment` ref when it was
  first opened, so a second machine's first pull merges two histories that
  share nothing. Nothing is lost on either side.
- **A push is refused when the Hub has moved** since this store last pulled:
  `asd pull`, then push again. The post-commit hook always pulls first.
- **A record both machines changed takes the newer revision**: the same rule
  `asd conclusions import` uses. A feedback verdict withdrawn on two machines
  with different reasons keeps the later withdrawal, on both machines, once
  each has pulled. The pull's `outcome` is then `folded`, and its `folded`
  field counts what came in.

## The git sidecar

With a Hub, the Hub is where judgment comes from. The hooks still export
`.asd/conclusions` on every commit, so it stays visible in git and in review,
but they no longer import it: an import could bring back a record the Hub has
since moved or replaced. `asd init` and `asd status` say which mode a
repository is in.

- Run by hand, `asd conclusions import` still imports. Only the hooks stand
  down; they mark themselves with `ASD_HOOK`.
- `asd status` warns when, with a Hub, the installed hooks still import on
  every run (hooks from an older `asd init`): run `asd init` to replace them.

## Teammates on older asd

asd 1.4.x keeps working on a connected repository. It reads and writes the
judgment on the namespace named after the store's directory, which this
release keeps in step on every open and shutdown, including after a pull. The
hooks this release installs are safe for it too: it ignores `asd pull` and
`asd push` (they fail quietly) and keeps importing `.asd/conclusions` as
before, since it doesn't know `ASD_HOOK`.

## Disconnect

```bash
asd remote remove hub                  # the repository goes back to git mode
asd remote remove hub --forget-token   # and remove the token kept for the Hub's URL
```

The Hub keeps its copy. `--forget-token` affects every repository connected to
that Hub on this machine.

## Troubleshooting

- **401**: the Hub wants a token this machine doesn't have, or has a wrong
  one. Store it again with `--token-stdin`, or check the variable a
  `--token-env` remote names. `asd remote list` shows which applies.
- **403**: the token reaches a different store; check `--store`.
- **"the hub's judgment has moved since this store last pulled"**: `asd pull`,
  then `asd push`.
- **A new worktree** gets a store of its own (its post-checkout hook indexes
  it), with the same store id but no remote: remotes are kept per store. Run
  `asd remote add` there too; the token is already in the keychain. Until
  then its hooks' pull and push do nothing, and they never reach another
  repository's store.

## See also

- [FEDERATION.md](FEDERATION.md): cross-repo context, and contracts on the Hub
- [repo-registry.md](repo-registry.md): the registry, and a repository's `store_id`
- `DESIGN.md`, Plan W: how judgment is laid out and synced
