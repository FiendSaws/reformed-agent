# Upstream Attribution and Ownership

Reformed Agent continues Shea Winkler's Rust port (`sheawinkler/hermes-agent-ultra`) from commit `c002f8c4` (`v0.22.0`).
The canonical upstream reference is `NousResearch/hermes-agent`.

## Credit and Provenance

1. Upstream history remains credited to upstream contributors.
2. The Rust implementation and operations layers remain credited to their original contributors.
3. Feature parity work is tracked through explicit parity artifacts and sync workflows rather than silent code copy.
4. Intentional divergences are documented in `docs/parity/intentional-divergence.json`.
5. Changes made after the fork are credited to Reformed Agent's contributors and recorded in this repository's Git history.
6. Selected portability and safety checks (including own-process-group signal guards, cross-platform filesystem-root checkpoint rejection, and single-board computer installation documentation) also draw inspiration from community Rust port work in `DonMikone/hermes-rust` (MIT License).
7. Code adapted from hermes-rust (`DonMikone/hermes-rust`, MIT), another Rust port of Hermes Agent, is listed with its licence notice in `NOTICE`.

## Current Sync Snapshot

Fetched on `2026-04-28`:

- `origin/main`: `22e5906eaac119e3788109c9554476d2a5ea301f`
- `upstream/main`: `4bf0e75ae95fe33b47391a73bcf9bf5c128dd75b`
- Upstream remote URL: `git@github.com:NousResearch/hermes-agent.git`

The latest sync report is stored at:

- `.sync-reports/upstream-sync-20260428-182056.txt`

## Why Sync Uses Queue/Gates

Reformed Agent and upstream histories can diverge over time.
Reformed Agent tracks parity through:

- fetch + parity queue generation
- differential parity gates
- controlled branch/PR sync automation
- explicit conflict triage and risk gating

Instead of blindly merging unrelated histories into the Rust workspace.

## Audit Commands

```bash
git fetch upstream main --prune
git rev-list --left-right --count origin/main...upstream/main
git log --oneline origin/main..upstream/main | head -100
git diff --name-status origin/main...upstream/main
```

## Legal Note

Use of upstream-referenced content must remain within the terms of each source repository's license and attribution requirements. This repository does not claim upstream ownership.
