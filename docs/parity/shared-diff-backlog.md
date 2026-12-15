# Shared-Different Backlog

Generated: `2026-12-15T10:02:03.842337+00:00`

## Summary

- Total shared-different paths: `791`
- Pending classification: `0`
- Pending functional review: `0`
- Deferred review (counted, not cleared): `5`
- Cleared non-runtime: `294`
- Cleared intentional divergence: `492`

## Status Counts

| Status | Count |
| --- | ---: |
| `cleared_intentional_divergence` | 492 |
| `cleared_non_runtime` | 294 |
| `deferred_review` | 5 |

## Workstream Counts

| Workstream | Count |
| --- | ---: |
| `WS3` | 99 |
| `WS4` | 235 |
| `WS5` | 436 |
| `WS6` | 1 |
| `WS8` | 20 |

## Pending Classification

| Path | Workstream | Action |
| --- | --- | --- |

## Pending Functional Review By Prefix

| Classification Path | Count |
| --- | ---: |

## Deferred

Not yet shown to match in Rust; each row is counted and has a review date.

| Path | Review date | Ledger | Reason |
| --- | --- | --- | --- |
| `plugins/dashboard_auth/basic/__init__.py` | 2027-02-18 | R2338 | Compared b51fbc73 with v0.23.2: upstream reworked the dashboard basic-auth provider (session revocation list, token kind and expiry checks, non-interactive mixin). Rust does not run this Python plugin, and no Rust code implements a basic-auth dashboard provider. Deferred until the dashboard auth providers are ported or dropped. |
| `plugins/hermes-achievements/dashboard/plugin_api.py` | 2027-02-18 | R2338 | Compared b51fbc73 with v0.23.2: upstream rewrote the achievements dashboard API (460 lines added, 627 removed). Rust does not run this Python plugin, and no Rust code implements the achievements dashboard. Deferred until that plugin is ported or dropped. |
| `plugins/model-providers/alibaba/__init__.py` | 2027-02-18 | R2338 | Compared b51fbc73 with v0.23.2: upstream added the alibaba-cn, alibaba-token-plan and alibaba-token-plan-cn profiles, the aliyun alias and DashScope's preserve-thinking extras. The Rust CLI already maps aliyun to alibaba (crates/hermes-cli/src/main/auth_providers.rs); the Rust provider tables (crates/hermes-agent/src/provider_profiles.rs, crates/hermes-core/src/providers.rs) have none of the 3 profiles or the extras. Deferred until ported. |
| `plugins/platforms/discord/voice_mixer.py` | 2027-02-18 | R2338 | Compared b51fbc73 with v0.23.2: upstream refactored its Discord voice mixer (child names and the speech flag removed, the mixer now a discord.AudioSource, ffmpeg resolution added). This tree's Rust mixer (crates/hermes-gateway/src/voice_mixer.rs) ports the b51fbc73 design; whether the mixing behaviour changed was not established. Deferred until compared. |
| `plugins/platforms/teams/plugin.yaml` | 2027-02-18 | R2338 | Compared b51fbc73 with v0.23.2: upstream declares 4 new Teams settings (TEAMS_HOST, TEAMS_REQUIRE_MENTION, TEAMS_INCOMING_WEBHOOK_URL and TEAMS_GRAPH_ACCESS_TOKEN). Rust reads TEAMS_INCOMING_WEBHOOK_URL and TEAMS_GRAPH_ACCESS_TOKEN for the meeting pipeline only (crates/hermes-cli/src/teams_pipeline_cli.rs, crates/hermes-tools/src/teams_pipeline/graph_backend.rs), and neither TEAMS_HOST nor TEAMS_REQUIRE_MENTION. Deferred until ported. |
