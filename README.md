<p align="center">
  <picture>
    <source media="(max-width: 600px) and (prefers-color-scheme: light)" srcset=".github/assets/banner-phone-light.svg">
    <source media="(max-width: 600px)" srcset=".github/assets/banner-phone.svg">
    <source media="(prefers-color-scheme: light)" srcset=".github/assets/banner-light.svg">
    <img src=".github/assets/banner.svg" width="100%" alt="Reformed Agent. A Rust port of Hermes Agent that runs without Python or Node.js. Pixel art of a hammer striking an anvil beside the Reformed Agent wordmark in slab-serif block letters.">
  </picture>
</p>

<div align="center">

[![CI](https://github.com/yungSNAT/reformed-agent/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/ci.yml?query=branch%3Amain) [![Codecov](https://codecov.io/gh/yungSNAT/reformed-agent/branch/main/graph/badge.svg)](https://app.codecov.io/gh/yungSNAT/reformed-agent/tree/main) [![Mutation score (cron notifications)](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FyungSNAT%2Freformed-agent%2Fmain%2F.github%2Fmutation-score%2Fbadge.json)](.github/mutation-score/report.md) [![Audit](https://github.com/yungSNAT/reformed-agent/actions/workflows/audit.yml/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/audit.yml?query=branch%3Amain) [![SonarCloud](https://sonarcloud.io/api/project_badges/measure?project=yungSNAT_reformed-agent&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=yungSNAT_reformed-agent)<br> [![VirusTotal lookup](.github/assets/badges/virustotal.svg)](https://www.virustotal.com/gui/home/search)
[![rust: 1.100.1](.github/assets/badges/rust.svg)](docs/releases/v0.25.0.md#rust-11001) [![licence: MIT](.github/assets/badges/licence.svg)](#licence)

[![CodeQL](https://github.com/yungSNAT/reformed-agent/actions/workflows/github-code-scanning/codeql/badge.svg?branch=main)](https://github.com/yungSNAT/reformed-agent/actions/workflows/github-code-scanning/codeql) [![OpenSSF Scorecard](https://img.shields.io/ossf-scorecard/github.com/yungSNAT/reformed-agent?label=Scorecard&labelColor=000000&style=flat)](https://scorecard.dev/viewer/?uri=github.com/yungSNAT/reformed-agent) [![Glama MCP server](https://glama.ai/mcp/servers/yungSNAT/reformed-agent/badges/score.svg)](https://glama.ai/mcp/servers/yungSNAT/reformed-agent)

[English](README.md) | [简体中文](README.zh-CN.md) | [Español](README.es.md)

[Install](#install) · [Use](#use) · [Against Hermes Agent](#against-hermes-agent) · [Against OpenClaw](#against-openclaw) · [Status](#status) · [Footprint](#footprint) · [What Reformed changes](#what-reformed-changes) · [Documentation](#documentation) · [Development](#development) · [Runtime features](#runtime-features) · [Credits](#credits) · [Licence](#licence)

</div>

Reformed Agent is a Rust-first autonomous agent runtime based on Hermes Agent that you run from the command line or through chat platforms. It installs as Rust binaries and needs no Python or Node.js runtime. It aims at functional parity with `NousResearch/hermes-agent` and includes controls for reliability, security and operator oversight. Upstream's source installer, by contrast, adds Python 3.14, Node.js, npm, pnpm, ripgrep and FFmpeg; tools that call another program, such as FFmpeg for video or `npx` for some MCP servers, still need it.

## Install

### Prebuilt binaries

Linux (`x86_64`, `aarch64`, `armv7` hard float, `i686` and `riscv64`) and macOS (`x86_64` and `aarch64`):

```bash
curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh -o install.sh
bash install.sh
```

Windows (`x86_64`, `aarch64` and `i686`, PowerShell):

```powershell
irm https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.ps1 -OutFile install.ps1
.\install.ps1
```

Homebrew (macOS and Linux):

```bash
test -d "$(brew --repository local/reformed)/Formula" || brew tap-new --no-git local/reformed
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/latest/download/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb" ||
  curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/packaging/homebrew/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb"
brew install local/reformed/reformed-agent
```

The repository copy of the formula is [`packaging/homebrew/reformed-agent.rb`](./packaging/homebrew/reformed-agent.rb).

Debian, Ubuntu, Fedora and Rocky Linux (`x86_64`, `aarch64`): from the first release after
v0.22.0, each release also carries a `.deb` and an `.rpm` per architecture, such as
`reformed-agent-linux-x86_64.deb` and `reformed-agent-linux-aarch64.rpm`. They are not in v0.22.0. Each is listed in
`SHA256SUMS` and signed and attested like the archives. Each installs `reformed` to
`/usr/bin` and puts the licence files in `/usr/share/doc/reformed-agent`. Install with your system package manager (with administrator privileges):

```bash
dpkg -i reformed-agent-linux-x86_64.deb     # Debian, Ubuntu (installs or upgrades)
rpm -U reformed-agent-linux-x86_64.rpm      # Fedora, Rocky Linux, RHEL
```

The `x86_64` packages hold the static musl build, so they install on any glibc (tested on Debian 12 and 13,
Rocky Linux 9, Fedora 42). The `aarch64` packages hold the glibc build, which needs glibc 2.39 or later
(Ubuntu 24.04, Debian 13, Fedora 40, Rocky Linux 10), and declare it. Check the file against `SHA256SUMS` first, as for an archive. Remove it with
`dpkg --purge reformed-agent` or `rpm -e reformed-agent`. The packages run no scripts.

[v0.25.0](./docs/releases/v0.25.0.md) adds Linux musl archives for `aarch64`,
`armv7`, `i686` and `riscv64` and Windows archives for `aarch64` and `i686`. Check the
[release assets](https://github.com/yungSNAT/reformed-agent/releases) for your
architecture before installing. The workflow tests `armv7` and `riscv64` under
QEMU user emulation. We have no test results from physical boards for those targets.

Before unpacking a release asset, both `install.sh` and [`scripts/install.ps1`](./scripts/install.ps1)
verify it against the release's `SHA256SUMS` and, when `cosign` is on `PATH`, verify `SHA256SUMS`
against its signature from this repository's release workflow for that tag. Releases after
v0.22.0 are signed with cosign 3: verify them with cosign 3.0 or later, and use each
archive's own `<archive>.sigstore.json` bundle with `cosign verify-blob --bundle`. Set
`HERMES_REQUIRE_SIGNATURE=true` to refuse any install that cannot be verified that way.
`install.sh` refuses a cosign older than 3.1.3 (2.6.5 on the 2 line), which can accept a
forged signature bundle.
Both installers and the default Cargo build expose `reformed`. Until the first
release with the new names, the installers and the Homebrew commands above
install the v0.22.0 binary under the name `reformed`; it keeps v0.22.0's home
`~/.hermes-agent-ultra` and welcome screen. For a source-built compatibility wrapper, select the `legacy-cli` feature and the `hermes` target explicitly.

To update an installed binary in place on Linux or macOS, run `reformed update --apply`.
It installs only releases of `yungSNAT/reformed-agent` signed by that repository's release
workflow; nothing at run time can name another repository, and it refuses to run whilst
`HERMES_UPDATE_REPO` is set. It needs cosign 3.1.3 or later (2.6.5 or later on the 2 line;
earlier releases can accept a forged signature bundle) in a `PATH` folder, and refuses an
older or unidentifiable one. It prints the cosign it uses; the check is only as sound as that
program. It verifies the signature on `SHA256SUMS` (the release's `SHA256SUMS.sigstore.json`
bundle) and the archive's checksum against that file, as `install.sh` does. It does not check
the per-archive bundles or the build provenance attestations below. It runs the new binary's
`--version` before the swap, swaps the binary atomically and keeps the old one as
`reformed.previous`. It refuses prereleases, downgrades, major version changes
(whilst the version is 0.x, every 0.x release counts as the same major version), a second
update running at the same time, Homebrew, Nix, cargo and system-package installs, and
Windows; use the installers or the package manager for those. `reformed update` alone
only reports whether a newer release exists, and names the repository it checked.

Each release archive also carries a build provenance attestation. To confirm that this
repository's release workflow built a downloaded archive, run the command below with that
archive's name. v0.22.0's Linux archive is `hermes-linux-x86_64.tar.gz`; from the first
release with the new names it is `reformed-agent-linux-x86_64.tar.gz`:

```bash
gh attestation verify hermes-linux-x86_64.tar.gz --repo yungSNAT/reformed-agent
```

### Container image

The Linux image supports `amd64`, `arm64`, `arm/v7`, `386` and
`riscv64`. The image includes the release binary
on Debian 13 with `sh`, `bash` and `git` for the agent's terminal and Git tools.
`<version>` is the release without its `v`; `latest` names the highest stable release.
The image runs as user 10000 and keeps its profile in `/data`; for a bind mount, add
`--user "$(id -u):$(id -g)"`.

```bash
docker run --rm ghcr.io/yungsnat/reformed-agent:<version> --version
```

To confirm that this repository's release workflow built and signed an image, look up
the digest its tag names and verify that digest with cosign 3.1.3 or later and the GitHub
CLI: the signature, the build provenance and the SBOM. Then run the image by that digest.

```bash
image=ghcr.io/yungsnat/reformed-agent
digest="$(docker buildx imagetools inspect "$image:<version>" --format '{{.Manifest.Digest}}')"
cosign verify "$image@$digest" \
  --certificate-identity https://github.com/yungSNAT/reformed-agent/.github/workflows/release.yml@refs/tags/v<version> \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
for type in https://slsa.dev/provenance/v1 https://cyclonedx.org/bom; do
  gh attestation verify "oci://$image@$digest" --repo yungSNAT/reformed-agent \
    --signer-workflow yungSNAT/reformed-agent/.github/workflows/release.yml \
    --source-ref refs/tags/v<version> --predicate-type "$type"
done
docker run --rm "$image@$digest" --version
```

The release workflow signs the image index and each platform's image, so `cosign verify`
also accepts the digest of any one platform's image.

### Raspberry Pi and single-board computers

Check the kernel with `uname -m` and the user space with `getconf LONG_BIT`.
A Pi with an `aarch64` kernel can still run 32-bit Raspberry Pi OS. If
`dpkg --print-architecture` reports `armhf`, use the Armv7 hard-float build.

For 64-bit Arm user space, the installer needs glibc 2.39 or later. Check
the version with `getconf GNU_LIBC_VERSION`. For Armv7 hard float and RISC-V
(`riscv64`), it needs a matching musl archive. Use v0.25.0 or later for
those archives and the 64-bit Arm musl archive.

**If your release lacks a suitable binary**, install Rust and build from source.

```bash
cargo install --git https://github.com/yungSNAT/reformed-agent hermes-cli --locked --bin reformed --root "$HOME/.local"
```

**Older 64-bit Arm systems** can also use a static archive when available. Download
`reformed-agent-linux-aarch64-musl.tar.gz` and `SHA256SUMS` from the same
[release](https://github.com/yungSNAT/reformed-agent/releases). Verify the archive
against the checksum before unpacking it. From the directory containing the
extracted binary, run `install -Dm755 reformed "$HOME/.local/bin/reformed"`.

**Boards with a compatible release archive** can use the installer.

```bash
(
  set -e
  installer=$(mktemp)
  trap 'rm -f -- "$installer"' EXIT
  curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh -o "$installer"
  bash "$installer" --dir "$HOME/.local/bin" --skip-setup
)
```

After installation, configure the agent and run the gateway in the foreground.

```bash
"$HOME/.local/bin/reformed" setup
"$HOME/.local/bin/reformed" gateway run
```

Keep the terminal open whilst the gateway runs. For an unattended board, use
the [container image](#container-image) or configure your own service.

### Desktop app

From v0.23.0, download the desktop installer for your platform from
[Releases](https://github.com/yungSNAT/reformed-agent/releases) and check it
against `SHA256SUMS`. Use the MSI on Windows x86_64, the DMG on Apple silicon
or the AppImage on Linux x86_64.

If the Windows installer finished but v0.23.0 did not open, install
[v0.23.1](./docs/releases/v0.23.1.md) or later. The app and its bundled
engine now start without a separate Visual C++ runtime.

If the v0.25.0 AppImage reports that `GLIBC_2.43` is missing, download
[v0.25.1](./docs/releases/v0.25.1.md) or later. The v0.25.1 desktop and
bundled engine both run on Ubuntu 24.04 with glibc 2.39.

The AppImage needs `libxkbcommon-x11` to open a window under X11.
If it reports a missing `libxkbcommon-x11.so` on Debian or Ubuntu, install the
`libxkbcommon-x11-0` package via `apt install libxkbcommon-x11-0` (with administrator privileges). Then launch the app from the download
directory.

```bash
chmod +x reformed-desktop-linux-x86_64.AppImage
./reformed-desktop-linux-x86_64.AppImage
```

#### Keep a turn running after closing the window

The desktop normally starts a private engine.
Closing the window stops that engine. When you reopen the same profile, the
app warns you about an interrupted turn. Check whether any tools ran before
choosing **Dismiss**. The app does not resend the prompt.

On first use, open the desktop without `--attach-gateway`, then close it.
The desktop creates its profile folder if it is missing.

To let a turn continue, start a shared gateway for an existing profile and
open the desktop with `--attach-gateway`. On Windows, use matching builds of
both executables from [v0.24.0](./docs/releases/v0.24.0.md) or later. Earlier installers cannot attach.

```powershell
$install = Join-Path $env:ProgramFiles 'Reformed Agent Desktop'
& "$install\reformed.exe" gateway ensure --json
if ($LASTEXITCODE -eq 0) {
    & "$install\reformed-desktop.exe" --attach-gateway
}
```

Reopen with the same option and profile. The window can rejoin a running
turn or show its completed reply. Keep the gateway running until the result
appears. If the gateway restarts, the app may have to report an unknown
outcome. Check the gateway with `reformed gateway status` and stop it with
`reformed gateway stop` when finished.

### Upgrading an existing install

**Upgrade before pruning sessions.** In v0.25.1, `reformed sessions prune`
can delete snapshots newer than the age you specify. Install
[v0.25.2](./docs/releases/v0.25.2.md) or later and check `reformed --version`
before using the command.

Before installing the renamed distribution, stop any running gateway with your
current installation's `gateway stop` command. If it has a macOS launchd
service, run that installation's `gateway uninstall` command too. The v0.22.0
shell installer and Homebrew formula installed `hermes-agent-ultra` and
`hermes-ultra`, so for them these commands are `hermes-ultra gateway stop` and
`hermes-ultra gateway uninstall`. Do not assume `hermes`: it may be upstream
Hermes's command, and would stop or uninstall upstream's gateway. If you
installed another way (a release archive copied by hand, `cargo install` or
`cargo binstall`), check the name first: `command -v <name>` shows the file it
runs and `<name> --version` should print `Reformed Agent 0.22.0`.
v0.22.0's `gateway stop` does not recognise a gateway started as
`hermes-ultra gateway run`: it reports the process as not running and removes
its PID file. Stop such a gateway with Ctrl+C in its terminal, or with
`kill "$(cat ~/.hermes-agent-ultra/gateway.pid)"` before running `gateway stop`;
the renamed release's `reformed gateway stop` recognises it.
After installing the renamed release and selecting
your existing or new profile, reinstall the service with `reformed gateway install`.
If a service installed by v0.22.0 is still there and the selected home is
`~/.hermes-agent-ultra` (the home that service runs on), `reformed gateway status`,
`reformed gateway stop` and `reformed gateway uninstall` act on it, and
`reformed gateway install` refuses until it is removed. From any other home they
act only on the renamed release's own service.

To keep using your existing profile, set `HERMES_HOME` to its directory before
installing and keep it set when starting the CLI. Both v0.22.0 and the renamed
release recognise it. The new release also accepts `REFORMED_AGENT_HOME`, and
still honours the earlier `HERMES_AGENT_ULTRA_HOME`, when `HERMES_HOME` is unset.
With no variable set, the default home is now `~/.reformed-agent`; whilst it holds
no profile (no `config.yaml`, `cli-config.yaml`, `gateway.json`, `state.db`, `auth.json`, `.env` or `profiles`
folder) and the previous default `~/.hermes-agent-ultra` holds one, every command,
`--profile` included, the desktop app, the desktop gateway, the HTTP server,
the installers and the bundled Google helper scripts keep using the previous
folder, and every binary prints one line naming both. Nothing is moved, copied or deleted.
To decline this and start a separate profile, complete `reformed setup` once with
`REFORMED_AGENT_HOME` set to `~/.reformed-agent`
(`REFORMED_AGENT_HOME=~/.reformed-agent reformed setup` in a POSIX shell); later
commands then use the new home without the variable.
Google Meet sign-ins saved by an earlier release under upstream's `~/.hermes`
are not read; sign in again, or set `HERMES_HOME` to that folder for the plugin.
Installing a v0.22.0 archive under the new command name
retains that version's profile behaviour and welcome screen. The renamed CLI
asks you to select a home before starting a session or service if its default
profile has no configuration or session database. Set `HERMES_HOME` to keep your
history, pass `--config-dir <directory>` for one invocation, or run
`reformed setup` to initialise the default profile.
For v0.22.0 use the compatible shell or PowerShell installer. The cargo-binstall
metadata targets the first release that publishes the renamed archives and executable.
For an older verified archive with a different root executable, pass
`--archive-member NAME` to the shell installer or `-ArchiveMember NAME.exe`
to the PowerShell installer. Both install it as `reformed`. Set
`HERMES_HOME` before requesting setup with an older binary.
Docker Compose mounts one existing profile into the gateway. Its dashboard command
enables the local API before starting that same gateway. Select the profile before
running `docker compose up`. If an override still declares a separate dashboard,
[remove that service before upgrading](./docs/security/network-egress-isolation.md#upgrading-an-existing-override).

Stop schedulers sharing a job store and upgrade them together. Older versions
cannot see scheduled run reservations. If a run was interrupted, check whether
its work finished before you retry it. If a change was saved locally but the
managed scheduler could not sync, check the reported job ID before retrying.
Restart the scheduler after restoring access to the store to reconcile the saved jobs.

For Rust callers, v0.23 adds fields to 3 public structs. Existing saved jobs and
reports still load. Use `CronJob::new` for a new job, or set `scheduled_claim`
to `None` and `revision` to `0` in a literal. Reload an existing job before
editing it. In `TaskResult`, set `turns_reported`, `tokens_reported` and
`cost_reported` according to which measurements were supplied. In
`AggregateMetrics`, count those tasks in `tasks_with_tokens` and
`tasks_with_cost`. Add `..` to patterns that unpack the old fields, for example
`let CronJob { id, schedule, .. } = job;`.

When registering the cron tool, bind the trusted caller with
`ScheduledCronjobBackend::new(scheduler).with_creator(owner)`. Build `owner`
from the caller’s identity and allowed tools at registration. An unbound
backend can still list jobs but refuses to create one.

If you use ContextLattice, copy the project name from an existing checkpoint
and set `HERMES_CONTEXTLATTICE_CHECKPOINT_PROJECT` to that exact value before restarting. The
agent and Kanban will keep writing to that project. When regenerating the
replay evidence index, pass `--checkpoint-project "$HERMES_CONTEXTLATTICE_CHECKPOINT_PROJECT"`
to keep its existing retrieval topics. A new installation uses `reformed-agent`
for checkpoints. The memory plugin keeps its own `CONTEXTLATTICE_PROJECT` setting.

For each repository with custom compression rules, copy its existing
`compression-rules.json` to `.reformed-agent/compression-rules.json` in the
repository root before restarting. Keep the original until you verify the
rules. If an older installation stored memory in a working directory, select
the original directory with `HERMES_HOME` to verify its contents before
moving them to your chosen profile.

The macOS webhook listener, webhook worker and nightly gate have separate
launchd labels. Read the `Label` from their installed LaunchAgents plists and
keep the prefix before `.upstream_webhook_listener`, `.upstream_webhook_worker`
or `.nightly_elite_gate`. Check the webhook jobs with `status-upstream-webhook-launchd.sh
--label-prefix <prefix> --log-dir <existing-logs>`. For removal, use
`uninstall-upstream-webhook-launchd.sh --label-prefix <prefix> --agents-dir <existing-plists>`.
Keep the environment file. Check the nightly job separately with its status
and uninstall scripts and the same prefix and agents directory. Confirm the old
jobs are unloaded before setup. Pass the existing `--env-file` and `--log-dir`
to webhook setup to retain the configuration and logs.

To move a profile to `~/.reformed-agent`, close its running sessions first.
Windows Credential Manager and macOS Keychain index token-store keys by
absolute path. If your profile uses either store, first open its token store at
the original path with `HERMES_TOKEN_STORE_CREDENTIAL_STORE=off` to move the key
into the profile's owner-only key file. Close the CLI before moving the directory.

The renamed DEB, RPM and Homebrew formula have new package identities. Remove
the earlier package through the package manager before installing the replacement.
Keep your profile directory when removing the package.

### From source

```bash
cargo install --git https://github.com/yungSNAT/reformed-agent hermes-cli --locked --bin reformed
```

Run `reformed setup` after installing. The upstream `hermes` command can coexist with Reformed Agent.

### From a checkout

```bash
git clone https://github.com/yungSNAT/reformed-agent.git
cd reformed-agent
bash scripts/install.sh
```

The installer checks for a matching prebuilt release archive first and falls back
to building from source with `cargo` when run from a checkout for a target without
a release asset. Set a custom install path with `INSTALL_DIR=/usr/local/bin`, and
pass `--setup` to run the setup wizard after installing.

## Use

Need a shorter path? See [README_QUICKSTART.md](./README_QUICKSTART.md).

Setup:

```bash
reformed setup
```

Interactive session:

```bash
reformed
```

Interactive mode is single-instance per Hermes home by default (prevents accidental parallel TUI sessions sharing the same state).  
If you intentionally want parallel interactive sessions, run:

```bash
HERMES_ALLOW_PARALLEL_INTERACTIVE=1 reformed
```

One-shot query:

```bash
reformed chat --query "summarize this repository"
```

`chat --query-file <path>` reads the prompt from a UTF-8 file of at most 4 MiB, and `--query-file -` reads it from standard input, so a long prompt stays off the command line.

A one-shot run (`-z "<prompt>"`, `chat --query` or `chat --query-file`) can be capped for that run alone. `--max-turns <N>` overrides `max_turns`, `HERMES_MAX_TURNS` and `HERMES_MAX_TURNS_UNLIMITED`; `--max-cost <USD>` overrides `agent.max_session_cost_usd` and must be 0 or a positive number. 0 lifts either limit for the run (config takes 0 for the cost cap, not for `max_turns`). A command run without a query and slash commands such as `-z "/init"` refuse the flags. When a flag's limit stops the run, the reply so far is still printed and stderr names the limit:

```bash
reformed -z "fix the failing test" --max-turns 20 --max-cost 0.50
```

| Exit code | One-shot outcome |
| --- | --- |
| 0 | Finished, or stopped by a limit set only in config (a cost stop prints the guard's note on stderr) |
| 1 | Error; the flags outside a query run, on a slash command or on a `-z` run under `HERMES_ONESHOT_APP_RUNTIME` or `HERMES_QUORUM_AUTO_ARM`, which they do not cover; or `--max-cost` on a run whose estimated spend stayed $0 (no usage or price reported, or a $0 price), which it could not stop, even when `--max-turns` also stopped it (an interrupted run excepted) |
| 2 | Usage error, such as `--max-cost NaN` |
| 3 | Stopped by `--max-turns` or `--max-cost`, also when the reply that crossed the cost cap was the complete final answer |

The cost cap is an estimate from each reply's reported usage and the model's listed price. It is checked after each reply, so spend can pass it by up to one reply; the reply that crosses it is kept and its text, if any, is printed, and the exit code is 3 even when that reply was the complete final answer (stdout then holds the whole answer). A reply with no usage or no listed price counts as $0, so a run that moves to such a model part way can pass the cap. At 80% of the cap the run switches to the first fallback model (`fallback_model`, `fallback_models` or `HERMES_FALLBACK_MODELS`), or to `openai:gpt-4o-mini` on OpenAI when none is set. A `--max-turns` stop asks the model for a summary in one more request, which the cost cap does not count. The summary request after a tool-loop guard stop (tool calls failing turn after turn) is not counted either; it cannot follow a cost stop, so spend still passes the cap by at most one reply. A query run the flags accept starts no sub-agent: `delegate_task` returns a pending request and spends nothing. Either flag also turns off, for that run, the end-of-run memory and skill review and the running of cron jobs (due jobs and the `cronjob` tool's `run`, which is refused), as each runs its own loop, which the limits would not count. A slash command (such as `/init` or a skill command) and a `-z` run under `HERMES_ONESHOT_APP_RUNTIME` or `HERMES_QUORUM_AUTO_ARM` run in the app runtime, which can start one, so the flags refuse both. Requests a tool makes itself (`vision_analyze`, `video_analyze`, `browser_vision`, `image_generate`, `video_generate`, `text_to_speech`, `tts_premium`, `web_search`, `web_extract`, `web_crawl`, `session_search` summaries and `mixture_of_agents`) are not counted by either flag.

Gateway mode, in the foreground. Without chat platforms the gateway serves only cron jobs and HTTP webhooks; `reformed gateway setup` enables platforms:

```bash
reformed gateway run
```

On Windows, Linux and macOS, `reformed gateway run` also serves the local
desktop over loopback. For an existing profile, run
`reformed gateway ensure --json` to start the gateway if needed. It serves
one profile and issues a fresh one-use ticket for each connection. See
[how to keep a turn running](#keep-a-turn-running-after-closing-the-window).

On Windows the control channel is a local named pipe. Use a local profile
directory and run both programs under the same Windows sign-in and elevation.
On Linux and macOS the gateway holds `gateway.lock`, answers on `gateway.sock`
(mode 0600) and writes `gateway_state.json`. It warns and disables local mode
if the socket path is too long or it cannot safely lock the home. SIGTERM
stops it as Ctrl+C does. The local protocol also serves [Hermes Desktop](https://github.com/NousResearch/hermes-agent/tree/v0.23.5/apps/desktop)
on Unix. Creating, renaming and deleting profiles from the desktop remains
unsupported.

Deep diagnostics bundle:

```bash
reformed doctor --deep --snapshot --bundle
```

### Migrating from Hermes

`reformed migrate` moves a Hermes Agent home into Reformed's:

```bash
reformed migrate                            # plan only: lists each item and writes nothing
reformed migrate --apply                    # migrate into a new home
reformed migrate --apply --into-existing    # add to a home that already exists
```

- It reads `~/.hermes` (`%LOCALAPPDATA%\hermes` on Windows, with `HERMES_DATA_DIR_SUFFIX`) unless `--from` names another home or a profile, and writes Reformed's home unless `--to` names another.
- It moves `config.yaml`, `.env`, the sessions in `state.db`, `memories/`, `skills/`, `SOUL.md`, `plugins/`, `cron/jobs.json` and `scripts/`. It does not move `auth.json`: sign in to each provider again.
- It replaces nothing. An item already in the Reformed home is listed and left unchanged, and a new home is removed again if the run fails. Links are neither followed nor copied, no file content is printed, and on Unix every file written is owner-only.
- Sessions convert as `import-hermes-sessions` converts an export. `state.db` is opened read-only; if it reports unapplied changes, stop Hermes, or start and stop it once.
- Cron jobs are written paused, because Reformed reads schedules in UTC. Cron expressions keep their fields, so check each one's time; interval and one-off jobs keep their times; a job Reformed cannot run the same way is skipped with its reason. Start each with `reformed cron resume <id>`.

### Importing from Claude Code or Codex

`reformed import-agent claude-code` or `reformed import-agent codex` brings that agent's setup into this home:

```bash
reformed import-agent claude-code            # plan only: lists each item and writes nothing
reformed import-agent claude-code --apply    # import
reformed import-agent codex --apply          # the same for Codex
```

- It reads `~/.claude` (Claude Code, with `~/.claude.json` beside it for MCP servers) or `~/.codex` (Codex, with MCP servers from `config.toml`) unless `--source` names another folder. It never reads either agent's credentials.
- `CLAUDE.md`, or Codex's `AGENTS.md` and `memories/*.md`, become entries in `memories/MEMORY.md`, within the memory tool's 2,200-character limit and scan; the old file is backed up first. MCP servers go into `config.yaml` (and `mcp_servers.json` for a command's arguments and environment); Codex's `env_http_headers` and `bearer_token_env_var` become `${VAR}` references. Each skill folder with a `SKILL.md` goes into `skills/claude-code-imports/` or `skills/codex-imports/`.
- It replaces nothing: a server or skill this home already has is listed and left alone. Environment variables and headers whose names look like secrets are left out and named, as are a memory entry or a skill that looks like it holds a credential; add them yourself. Permission rules and custom slash commands have no equivalent here and are listed as skipped.

### Embedding in another program

[`hermes_agent::embed`](crates/hermes-agent/src/embed.rs) runs the agent loop inside another Rust program, with that program's own provider and tools:

```rust
let agent = Agent::builder(provider)              // any LlmProvider
    .model("gpt-4o-mini")
    .tool(schema, |args| Ok(answer(args)))        // the program's own tools
    .build()?;
let reply = agent.ask("What time is it?").await?; // reply.text, reply.ending
```

- By default the agent runs in its own empty home, removed when it is dropped, and reads nothing of the person running the program: no `SOUL.md`, memories or skills from `HERMES_HOME`, and no `AGENTS.md`, `@file:` references, code index or LSP notes from the working folder. It posts no checkpoint anywhere. `.home(path)` points it at a Hermes home instead.
- A model is required, and `max_turns` defaults to 30. `reply.ending` says whether the run finished or stopped at the turn limit, the cost cap, an interrupt or another reason.

[Check the install without an API key](./README_QUICKSTART.md#check-the-version-and-profile) · [Downloads](https://github.com/yungSNAT/reformed-agent/releases/latest) · [Release smoke proof](./docs/demo.md#release-artefact-smoke)

## Against Hermes Agent

What Reformed has against [Hermes Agent v0.23.1](https://github.com/NousResearch/hermes-agent/releases/tag/v0.23.1) (`3b421578`, released 10 November 2026), checked on 16 November 2026 against this repository's `main` and Hermes's source at that tag. Each cell links its evidence.

| Area | Reformed Agent | Hermes Agent v0.23.1 |
| --- | --- | --- |
| Runtime | One Rust binary; no Python or Node.js ([Footprint](#footprint)) | Python 3.14, Node.js, npm, pnpm, ripgrep and FFmpeg, from its installer ([README](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/README.md?plain=1#L53-L55)) |
| Start-up and size | 35.5 ms cold `--version`; 59.7 MB binary ([Footprint](#footprint)) | 881 ms cold `--version`; 901.6 MB install directory ([Footprint](#footprint)) |
| Install | Prebuilt release binaries (Linux, macOS and Windows) via [`scripts/install.sh`](./scripts/install.sh), [`scripts/install.ps1`](./scripts/install.ps1) and [Homebrew formula](#install), plus `cargo install` from source; no Termux APT repository or MSIX package ([Install](#install)) | One-line installers for Linux, macOS, WSL2 and Windows, a Termux APT repository and an MSIX package ([README](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/README.md?plain=1#L35-L61)) |
| Desktop app | None on 16 November. [Desktop installers](#desktop-app) from v0.23.0 | Hermes Desktop ([`apps/desktop`](https://github.com/NousResearch/hermes-agent/tree/v0.23.1/apps/desktop)) |
| Terminal UI | Yes, on Ratatui ([`hermes-cli/src/tui`](./crates/hermes-cli/src/tui)) | Yes ([README](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/README.md?plain=1#L24)) |
| Chat platforms | 17 built in: BlueBubbles, DingTalk, Discord, Email, Feishu, Home Assistant, Matrix, Mattermost, ntfy, QQ Bot, Signal, Slack, SMS, Telegram, WeCom, Weixin and WhatsApp ([`platforms`](./crates/hermes-gateway/src/platforms), enabled by [`gateway-adapters-all`](./crates/hermes-cli/Cargo.toml)) | 26 bundled, adding A2A, Buzz, Google Chat, IRC, LINE, Photon, Raft, SimpleX, Teams and WhatsApp Cloud ([`plugins/platforms`](https://github.com/NousResearch/hermes-agent/tree/v0.23.1/plugins/platforms)); Home Assistant is an official plugin ([catalogue](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/plugin-catalog/homeassistant.yaml)) |
| API server and webhooks | Yes ([`api_server`](./crates/hermes-gateway/src/platforms/api_server.rs), [`webhook`](./crates/hermes-gateway/src/platforms/webhook.rs)) | Yes ([`api_server.py`](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/gateway/platforms/api_server.py), [`webhook.py`](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/gateway/platforms/webhook.py)) |
| Terminal backends | Local, Docker, SSH and Singularity in every build. Modal and Daytona are left out of the build; configuring one stops commands and file operations with an error rather than running them locally ([`manager.rs`](./crates/hermes-environments/src/manager.rs)) | Local, Docker, SSH, Modal, Daytona and Vercel Sandbox ([`tools/environments`](https://github.com/NousResearch/hermes-agent/tree/v0.23.1/tools/environments)); Singularity is an official plugin ([catalogue](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/plugin-catalog/singularity.yaml)) |
| Importing another agent | From Hermes ([`migrate`](./crates/hermes-cli/src/commands/hermes_migrate.rs), with a dry run by default), Claude Code, Codex and Cursor ([`import-agent`](./crates/hermes-cli/src/agent_import.rs), likewise) and OpenClaw ([`claw migrate`](./crates/hermes-cli/src/claw_migrate.rs)) | From OpenClaw, Claude Code, Codex and others through the official `agent-importers` plugin ([catalogue](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/plugin-catalog/agent-importers.yaml)) |
| Cron, MCP, ACP, skills, subagents | Yes ([`hermes-cron`](./crates/hermes-cron), [`hermes-mcp`](./crates/hermes-mcp), [`hermes-acp`](./crates/hermes-acp), [`hermes-skills`](./crates/hermes-skills), [`delegation.rs`](./crates/hermes-tools/src/tools/delegation.rs)) | Yes ([README](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/README.md?plain=1#L26-L28), [MCP](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/README.md?plain=1#L178), [`acp_adapter`](https://github.com/NousResearch/hermes-agent/tree/v0.23.1/acp_adapter)) |
| Batch trajectories and RL training | None. The `rl_*` training tools and the batch runners behind them were removed: they reported simulated runs and wrote fixed text without calling a model | Yes ([README](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/README.md?plain=1#L30), [`batch_runner.py`](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/batch_runner.py), [`trajectory_compressor.py`](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/trajectory_compressor.py)) |
| Documentation | This README, the guides under [Documentation](#documentation) and a site at [yungsnat.github.io/reformed-agent](https://yungsnat.github.io/reformed-agent/) | A site at [hermes-agent.nousresearch.com/docs](https://hermes-agent.nousresearch.com/docs/) |
| Licence | MIT ([LICENSE](./LICENSE)) | MIT ([LICENSE](https://github.com/NousResearch/hermes-agent/blob/v0.23.1/LICENSE)) |

Slash-command and surface parity is measured against upstream v0.23.6, the pinned revision; see [Status](#status).

## Against OpenClaw

What Reformed has against [OpenClaw v2026.11.4](https://github.com/openclaw/openclaw/releases/tag/v2026.11.4) (`d843d6af`, released 16 November 2026), checked on 16 November 2026 against this repository's `main` and OpenClaw's source at that tag. Each cell links its evidence.

| Area | Reformed Agent | OpenClaw v2026.11.4 |
| --- | --- | --- |
| Runtime | One Rust binary; no Python or Node.js ([Footprint](#footprint)) | Node.js 24.16 or later, or 26.1 or later; its installers provide one when needed ([README](https://github.com/openclaw/openclaw/blob/v2026.11.4/README.md?plain=1#L26-L41)) |
| Start-up and size | 46.7 ms cold `--version`; 44.8 MB binary ([Footprint](#footprint), measured against v2026.11.3) | 577 ms cold `--version`; 546.8 MB npm prefix, at v2026.11.3 ([Footprint](#footprint)) |
| Install | Prebuilt release binaries for Linux, macOS, WSL2 and Windows, Homebrew formula, and `cargo install` from source; no npm package ([Install](#install)) | Installers for macOS, Linux, WSL2 and Windows, and the `openclaw` npm package ([README](https://github.com/openclaw/openclaw/blob/v2026.11.4/README.md?plain=1#L24-L47)) |
| Desktop and mobile apps | None on 16 November. [Desktop installers](#desktop-app) from v0.23.0 | Apps for macOS, iOS, Android, Windows and Linux ([README](https://github.com/openclaw/openclaw/blob/v2026.11.4/README.md?plain=1#L18), [`apps`](https://github.com/openclaw/openclaw/tree/v2026.11.4/apps)) |
| Chat platforms | 17 built in ([Against Hermes Agent](#against-hermes-agent)); OpenClaw has no channel for BlueBubbles, DingTalk, Home Assistant, ntfy, QQ Bot, WeCom or Weixin | 25 bundled channel plugins, adding Buzz, ClickClack, Google Chat, iMessage, IRC, LINE, Microsoft Teams, Nextcloud Talk, Nostr, Raft, Synology Chat, Tlon, Twitch, X, Zalo and Zalo Personal (the plugins in [`extensions`](https://github.com/openclaw/openclaw/tree/v2026.11.4/extensions) whose `openclaw.plugin.json` has the `channels` category); email arrives through an IMAP trigger ([`imap`](https://github.com/openclaw/openclaw/blob/v2026.11.4/extensions/imap/openclaw.plugin.json)) |
| Importing another agent | From Hermes ([`migrate`](./crates/hermes-cli/src/commands/hermes_migrate.rs)), Claude Code, Codex and Cursor ([`import-agent`](./crates/hermes-cli/src/agent_import.rs)) and OpenClaw ([`claw migrate`](./crates/hermes-cli/src/claw_migrate.rs)) | From Hermes, Claude Code and Claude Desktop ([`migrate-hermes`](https://github.com/openclaw/openclaw/blob/v2026.11.4/extensions/migrate-hermes/openclaw.plugin.json), [`migrate-claude`](https://github.com/openclaw/openclaw/blob/v2026.11.4/extensions/migrate-claude/openclaw.plugin.json)) |
| Licence | MIT ([LICENSE](./LICENSE)) | MIT ([LICENSE](https://github.com/openclaw/openclaw/blob/v2026.11.4/LICENSE)) |

## Status

- **Base.** Reformed Agent continues Shea Winkler's Rust port from commit `c002f8c4`.
- **Releases.** [GitHub Releases](https://github.com/yungSNAT/reformed-agent/releases) has published checksummed, cosign-signed archives for Linux x86_64/aarch64/musl, macOS x86_64/aarch64 and Windows x86_64 since [v0.22.0](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.22.0). That tag includes `install.sh` and its original Homebrew formula. See [Install](#install) for the current formula and additional build targets.
- **Command and home.** Run `reformed`. Its default home is `~/.reformed-agent`.
- **Parity:** the [parity dashboard](./docs/parity/PARITY_DASHBOARD.md) reports the latest checked comparison against the [pinned upstream revision](./docs/parity/upstream-reference.txt). See the [slash-command divergences](./docs/parity/slash-command-divergence.json) for missing commands, the [intentional divergence rules](./docs/parity/intentional-divergence.json) for omitted files, the [shared-file backlog](./docs/parity/shared-diff-backlog.md) for deferred reviews and the [test coverage audit](./docs/parity/test-coverage-audit.md) for missing or outdated evidence. The [global parity proof](./docs/parity/global-parity-proof.md) records the release gate result and the checks that determine it.
- **Drift:** upstream has moved since the pin. The daily [Parity Audit](https://github.com/yungSNAT/reformed-agent/actions/workflows/parity-audit.yml) run reports the current gap against upstream `main` in its job summary.
- **Windows:** hosted CI only cross-builds for Windows. The tests of `hermes-config`, `hermes-cron`, `hermes-environments` and `hermes-tools` pass in a local Windows run (`cargo test -p hermes-config -p hermes-cron -p hermes-environments -p hermes-tools`); the other crates' tests have not been run on Windows. Local shell commands and cron scripts need a POSIX `sh` from Git for Windows or MSYS2 on PATH. They run without shell init files.
- **Code analysis:** the [SonarCloud](https://sonarcloud.io/project/overview?id=yungSNAT_reformed-agent) ratings cover the Rust crates in `crates/` and the other files outside the excluded paths. Content inherited from the Rust port (`scripts/`, `skills/`, `optional-skills/`, `ui-tui/`, `plugins/`, `tests/` and `website/`) and the vendored crates in `third_party/` are excluded from analysis; [`.sonarcloud.properties`](./.sonarcloud.properties) lists each path and why.

## Footprint

Reformed Agent v0.22.0 had the smallest installed payload of the 4 Linux builds in the
[28 November 2026 footprint benchmark](docs/installed-footprint-benchmark.md) (43,504,416 bytes / 41.49 MiB, 18.1% smaller than the next smallest build).

In the [12 December 2026 benchmark](docs/installed-footprint-benchmark.md#12-december-2026-benchmark) on 1 x86_64 Linux machine (CachyOS, Linux 7.3.8-1-cachyos, 16 CPU threads, 31 GiB RAM, manifest SHA-256 `bb2490df707a386d1affe72f9254fb4324e100693c4702d73a7e8b57f5d38153`):

- **Against Hermes Agent v1.0.2 (`750c82d8c6ea`):** 43,504,416 B vs 1,100,662,323 B installed payload (25.3x smaller); `--version` 60.111 ms / 8,036 KiB peak RSS vs 1,544.649 ms / 37,336 KiB cold (25.7x faster, 4.6x less RAM) and 5.795 ms / 8,418 KiB vs 610.519 ms / 37,654 KiB warm (105.4x faster, 4.5x less RAM).
- **Against OpenClaw v2026.12.8 (Node.js v26.15.0):** 43,504,416 B vs 607,028,615 B installed payload (14.0x smaller); `--version` 60.111 ms / 8,036 KiB vs 345.215 ms / 57,200 KiB cold (5.7x faster, 7.1x less RAM) and 5.795 ms / 8,418 KiB vs 76.732 ms / 57,648 KiB warm (13.2x faster, 6.8x less RAM).
- **Against mercury-hermes-rust-rewrite v0.3.0:** 19,111,557 B vs 111,834,063 B `.tar.gz` download (5.9x smaller), 43,238,136 B vs 271,535,217 B extracted (6.3x smaller), 1 vs 2,979 files, 3 (0 GUI/audio) vs 69 (26 GUI/audio) distinct external shared libraries, gateway HTTP 200 in 0.1465 s vs 0.5396 s cold (3.7x faster) and 0.0265 s vs 0.0662 s warm (2.5x faster), 24,544 KiB vs 50,768 KiB RSS (2.1x less), 21,887 KiB vs 44,072 KiB PSS (2.0x less) and 0.0% vs 0.1% idle CPU.

Historical 4 December 2026 gateway figures (19,111,557 B against 110,172,279 B, 0.0617 s warm against 0.1863 s, 23,268 KiB against 41,876 KiB) are preserved in [docs/installed-footprint-benchmark.md](docs/installed-footprint-benchmark.md#release-download-install-and-gateway-start-against-a-comparable-rust-rewrite).

Historical measurements from 13 November 2026 against Hermes Agent v0.23.1 and 15 November 2026 against OpenClaw v2026.11.3:

| Measure | Reformed Agent at `5cdde8fd` | Hermes Agent v0.23.1 (`3b421578`) |
| --- | --- | --- |
| Installed size | 59.7 MB binary (21.0 MB as the release `.tar.gz`) | 901.6 MB install directory, 2.68 GB home after install |
| `--version`, cold page cache | 35.5 ms, 13.9 MiB peak RSS | 881 ms, 36.5 MiB peak RSS |
| `--version`, warm | 4.6 ms, 13.9 MiB | 353 ms, 37.0 MiB |
| `doctor`, cold page cache | 55.0 ms, 14.2 MiB | not comparable (see below) |
| `doctor`, warm | 9.2 ms, 14.3 MiB | not comparable |

Method:

- Machine: one x86_64 Linux machine (AMD Ryzen 7 4800H, 4 CPU threads available to the run, 31 GiB RAM) running CachyOS with Linux 7.3.3 and rustc 1.99.1. It was not idle: the load average was 2.46 before the runs and 2.35 after.
- Network: none. Both tools ran in a network namespace with no interfaces up, each in its own scratch home (empty before the first run for Reformed, as the installer left it for Hermes), with no account or key.
- Builds: the [original benchmark method](https://github.com/yungSNAT/reformed-agent/blob/1b1d4677e3bd705673d368c82fd9e96385798dfd/README.md#footprint) records the target and installation commands used for these measurements. The current CLI builds with `cargo build --locked --release -p hermes-cli --bin reformed`.
- Figures: wall-clock medians of 5 cold runs (page cache dropped before each) and 10 warm runs. Peak RSS is the largest resident set of any process in the run.
- Hermes `doctor`: it runs 44 network connectivity checks, so offline it took about 95 s and exited 1. That is not a start-up time.

Against OpenClaw, measured on 15 November 2026 on the same machine with the same method except as noted:

| Measure | Reformed Agent at `a9fa2077` | OpenClaw v2026.11.3 |
| --- | --- | --- |
| Installed size | 44.8 MB binary | 546.8 MB npm prefix, 332.9 MB home after install |
| `--version`, cold page cache | 46.7 ms, 12.4 MiB peak RSS | 577 ms, 65.8 MiB peak RSS |
| `--version`, warm | 5.2 ms, 12.3 MiB | 98.2 ms, 66.2 MiB |

- OpenClaw was installed by the npm route in its README (`npm install -g openclaw@2026.11.3 --allow-scripts=openclaw`) into a scratch prefix and home, with the machine's Node.js v26.13.1, which the installed size leaves out. Both tools ran with an empty scratch home.
- The machine was busier than for the Hermes table: the load average was 7.19 before the runs and 5.28 after, so Reformed's figures here differ from the table above.

These are start-up and size figures from 1 machine, not a general speed comparison.

## What Reformed changes

- `Reformation skin`: the default terminal theme, a palette for a pure black canvas
- `Hermes history import`: `reformed import-hermes-sessions <export.jsonl> --profile-dir <dir>` converts a Hermes JSONL session export into resumable, searchable sessions in a new profile
- `Hermes home migration`: `reformed migrate` (see [Migrating from Hermes](#migrating-from-hermes))
- `Tool guard`: `security.tool_guard` names a program that speaks Claude Code's PreToolUse hook format; when it is set, local terminal commands, `write_file`, `patch` and cron scripts ask it first and run only on a clean allow (see [security.md](./website/docs/user-guide/security.md))
- `Stream lifetime cap`: `agent.stream_max_lifetime`, ported from Hermes
- `Pinned parity reference`: the parity gates compare against one recorded upstream revision, so a day's upstream commits cannot fail an unrelated change
- `Provider routing`: retries keep the configured endpoint and provider-specific credentials. Vertex AI supports service-account credentials and application default credentials.
- `Gateway replies`: API replies keep the final answer after tool progress messages and handle streaming previews and UTF-8 chunks.
- `Browser tools`: local and cloud browsers use Chrome DevTools Protocol, with HTTP discovery for cloud sessions and screenshot analysis through the configured vision model.
- `Windows`: cron scripts and local shell commands find `sh` through the inherited PATH, cron refuses rooted and drive-relative script paths, text-to-speech command providers run without a shell and debug builds of the CLI no longer overflow the stack.
- `Container image`: the Dockerfile builds with the pinned toolchain and the image runs as an unprivileged user.
- `Lint gate`: `cargo clippy --workspace --all-targets -- -D warnings` passes on Linux and Windows, and the warning allowlist is empty.

## Documentation

Guides for this fork live in the repository, and the documentation site is at [yungsnat.github.io/reformed-agent](https://yungsnat.github.io/reformed-agent/).

- [README_QUICKSTART.md](./README_QUICKSTART.md): install, setup and a first session.
- [Installer troubleshooting](./docs/installer-troubleshooting.md): `command not found` and other install problems.
- [MCP](./docs/mcp.md): connecting MCP servers, and serving Reformed's tools over MCP.
- [Local backends](./docs/local-backends.md): local and self-hosted model endpoints.
- [Session lifecycle](./docs/session-lifecycle.md): where sessions live and who owns them.
- [Security](./website/docs/user-guide/security.md): command approval, the tool guard and other controls.
- [Demo and readiness](./docs/demo.md): the source-tree proof path and the release smoke evidence.
- [Parity reports](./docs/parity/README.md) and [upstream sync](./docs/upstream-sync.md): how parity is measured and upstream changes are brought in.
- [How a turn runs](./docs/architecture/how-a-turn-runs.md): from a prompt to the answer, with the file that owns each step.
- [Decision records](./docs/decisions/README.md): the pinned upstream parity reference and the Rust runtime without Python.
- [CONTRIBUTING.md](./CONTRIBUTING.md): development setup, PR rules and the no-stub gate.

The user guide under [`website/docs`](./website/docs) is inherited from Hermes Agent and the original Rust port and is only partly updated for this fork; the site leaves out the pages not yet checked against it. Where it disagrees with this README, the README describes this fork; for example, its configuration page lists 7 terminal backends, but this fork's build has 4: local, Docker, SSH and Singularity (see [Against Hermes Agent](#against-hermes-agent)).

## Development

Repo-local CI is the authoritative gate for development and release confidence.
GitHub Actions are a hosted mirror of the repo contract when they run; they are
not required as the source of truth.

The parity governance tests use pytest 9.2.0. Set `PARITY_PYTHON` to the
Python executable for that environment if it differs from `python3`.

```bash
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target} cargo run --locked -q -p hermes-parity-tools -- run-repo-ci
```

On Windows (PowerShell 7, with Git Bash and Python 3 installed):

```powershell
cargo run --locked -q -p hermes-parity-tools -- run-repo-ci
```

Set `$env:PARITY_PYTHON` if your Python 3 executable with pytest 9.2.0 is not on `PATH`.

The Rust toolchain is pinned in [`rust-toolchain.toml`](./rust-toolchain.toml). See [docs/demo.md](./docs/demo.md) for the one-command demo/readiness path.

Interested in helping? Start with [CONTRIBUTING.md](./CONTRIBUTING.md) for setup, PR expectations, parity rules, and the no-stub completeness gate.

Questions and ideas are welcome in [Discussions](https://github.com/yungSNAT/reformed-agent/discussions).

## Runtime features

### What You Get

- Fully Rust-native core runtime (agent loop, tools, gateway, skills, CLI/TUI)
- Multi-provider inference routing and OAuth-capable provider flows
- First-class local/self-host backends: Ollama, llama.cpp/llamafile, vLLM, MLX, Apple ANE endpoint, SGLang, TGI, LM Studio, LMDeploy, LocalAI, KoboldCpp, text-generation-webui, TabbyAPI
- Tool runtime with policy enforcement, MCP integration, cron, and memory backends
- Parity upkeep system for upstream drift triage and controlled roll-forward
- Production operations surface (`doctor`, replay traces, sync gates, parity artifacts)

### Upstream parity

`NousResearch/hermes-agent` is the canonical upstream product surface.  
Reformed Agent keeps that surface in scope while focusing on:

- deterministic Rust execution paths
- explicit safety and policy controls
- better observability and incident debugging
- easier operator workflows for long-running local and gateway sessions

### Differentiation vs Upstream

Reformed Agent keeps parity work separate from intentional extensions.

- `Runtime policy engine`: enforce/audit/simulate tool policy decisions at runtime
- `Session branching + time-travel`: checkpoint/rollback/replay navigation from the TUI
  - Keep the Git worktree below the filesystem root. Checkpoint capture, restore and rollback of pending file changes refuse drive, share and Unix roots. If a revert started in an older version is still pending at a root, preserve the journal and backup and review the affected files before resuming work.
- `Tool-call simulator`: preview policy allow/deny outcomes before running risky tool invocations
- `Adaptive repo-review budget controls`: tune discovery-loop trimming live (`balanced/aggressive/relaxed/off`)
- `Semantic repo graph`: inspect dependency hubs/edges with inline Mermaid preview
- `Provider QoS router controls`: inspect route learning/health and apply autotune from chat
- `Live session eval harness`: score real saved sessions and gate quality trends from actual usage
- `RTK raw-mode controls`: inspect unwrapped tool payloads when debugging integrations
- `Memory fusion`: ContextLattice + external memory providers with scoring/fusion logic
- `One-true-harness cockpit`: `/harness` and `harness_cockpit` unify skills, proof, OIDC, replay, objectives, onboarding, and chaos probes
- `Ultra autonomy cockpit`: `ultra_autonomy`, `/harness autonomy`, and `harness.autonomy` expose task boards, loop detection, resource-governed subagents, ContextLattice-first memory lifecycle, channel surfaces, and objective-to-board planning
- `One-command always-on UX`: `reformed up` composes gateway service install/start/status into a single operator command
- `Advanced sync gates`: differential parity checks, red-team/adversarial gating, elite sync gate
- `Operational tooling`: deep doctor snapshots, replay traces, queue-based upstream webhook sync
- `Rust-only implementation strategy`: parity in Rust first; no direct Python runtime vendoring

### Memory Setup

Mem0 memory setup supports cloud, self-hosted, and OSS-style endpoints:

```bash
reformed memory setup mem0 --mode selfhosted --host http://127.0.0.1:24220 -y
```

Add `--api-key ...` only when the self-hosted server requires auth; Hermes writes the host to `mem0.json` and the secret to `$HERMES_HOME/.env`.

### Skip API-key collection With Nous Portal

Reformed Agent still supports direct provider and per-tool keys. If you prefer one managed subscription for model access plus hosted tool backends, [Nous Portal](https://portal.nousresearch.com) can cover:

- 300+ models, selectable with `/model <name>`.
- Tool Gateway routing for web search, image generation, text-to-speech, and cloud browser backends.

Fresh install path:

```bash
reformed setup --portal
```

That starts Nous OAuth setup, sets Nous as the provider, and enables Tool Gateway routing. Inspect the current state with:

```bash
reformed portal info
```

You can still bring your own keys for individual tools; gateway routing is per backend, not all-or-nothing.

### Operator Commands

Optional Sentrux MCP profile:

Full MCP guide: [docs/mcp.md](./docs/mcp.md). Browse the MCP server tools, check the quality score or test online with [Glama MCP Inspector](https://glama.ai/mcp/inspector) on the [Glama MCP listing](https://glama.ai/mcp/servers/yungSNAT/reformed-agent).

```bash
reformed mcp sentrux
reformed mcp sentrux-status
```

With many MCP servers, set `mcp_tool_mode: gateway` in `config.yaml`. The model then sees one `mcp` tool that searches and calls the servers' tools, so its tool list stays the same as servers connect or change their tools, and the provider's prompt cache keeps hitting. The default, `direct`, lists every MCP tool. The mode covers the servers in `config.yaml`, not those an ACP client passes; with a tool policy allowlist, allow `mcp` as well as the MCP tools.

Key operator commands:

```bash
# Capability diagnostics for current or target model
/model explain
/model why-not --cap tools,reasoning --min-context 200000
/swarm status
/swarm plan graph
/swarm run 4 sequential

# Deterministic trace controls
/raw trace status
/raw trace verify
/raw trace export 200

# Runtime policy packs
/policy list
/policy strict
/policy standard
/policy dev

# Adaptive intelligence-performance autopilot
/ops autopilot status
/ops autopilot run
/ops autopilot recommend
/ops autopilot apply

# OpenHuman-derived P0/P1 operator control-plane
/commands search boot
/boot quick
/boot profile prod
/walkthrough start quick
/walkthrough insights
/integrations status
/integrations repair
/integrations snapshot
/triage eval webhook "secret leak panic outage"
/triage feedback webhook critical "secret leak panic outage"
/subconscious status
/subconscious profile strict
/subconscious run 2 --dry-run
/compress rules recommend
/compress rules autotune apply user

# Session time-travel + simulation
/timetravel list
/timetravel goto <snapshot>
/simulate terminal {"cmd":"ls -la"}

# QoS + eval runtime surfaces
/qos status
/qos health
/ops budget balanced
/ops eval run
```

### Local Backends

`reformed setup` now includes local/self-host provider options with no mandatory API key:

- `ollama-local` (default `http://127.0.0.1:11434/v1`)
- `llama-cpp` (default `http://127.0.0.1:8080/v1`)
- `vllm` (default `http://127.0.0.1:8000/v1`)
- `mlx` (default `http://127.0.0.1:8080/v1`)
- `apple-ane` (default `http://127.0.0.1:8081/v1`)
- `sglang` (default `http://127.0.0.1:30000/v1`)
- `tgi` (default `http://127.0.0.1:8082/v1`)
- `lmstudio` (default `http://127.0.0.1:1234/v1`)
- `lmdeploy` (default `http://127.0.0.1:23333/v1`)
- `localai` (default `http://127.0.0.1:8080/v1`)
- `koboldcpp` (default `http://127.0.0.1:5001/v1`)
- `text-generation-webui` (default `http://127.0.0.1:5000/v1`)
- `tabbyapi` (default `http://127.0.0.1:5000/v1`)

Override endpoint URLs via env vars:

- `OLLAMA_BASE_URL`
- `LLAMA_CPP_BASE_URL`
- `VLLM_BASE_URL`
- `MLX_BASE_URL`
- `APPLE_ANE_BASE_URL`
- `SGLANG_BASE_URL`
- `TGI_BASE_URL`
- `LMSTUDIO_BASE_URL`
- `LMDEPLOY_BASE_URL`
- `LOCALAI_BASE_URL`
- `KOBOLDCPP_BASE_URL`
- `TEXT_GENERATION_WEBUI_BASE_URL`
- `TABBYAPI_BASE_URL`

Detailed guide: [docs/local-backends.md](./docs/local-backends.md)

### Built-In Context + Memory Behavior

Reformed Agent loads project and persona context:

- `SOUL.md`
- `AGENTS.md`
- `DESIGN.md`
- `.hermes.md` / `HERMES.md`
- `MEMORY.md` / `USER.md`

Subdirectory discovery is enabled so context follows the code path being edited.

### Skills and Registry Surface

Skills commands support multi-registry search/install and local tap flows.

- Default GitHub skill taps include OpenAI, Anthropic, VoltAgent, Matt Pocock,
  Addy Osmani, Google, Obsidian, design-skill, Loopy, GitHub Copilot, gstack,
  and MiniMax roots where those repos expose a clear skill directory.
- Registry-aware installs include:
  - `official/...`
  - `skills.sh/...`
  - `github/...`
  - `lobehub/...`
  - `clawhub/...`
  - `claude-marketplace/...`
- Mandatory skill security scanning runs before install and before use.

Use `/harness` in the TUI or the `harness_cockpit` tool for the curated
one-true-harness index, including Matt Pocock `teach`, `domain-modeling`,
`grill-with-docs`, `codebase-design`, and architecture-deepening workflows.
Use `/harness autonomy` or the `ultra_autonomy` tool for board execution,
loop detection, resource admission, ContextLattice-first memory lifecycle, and
objective-to-board planning. Dashboard clients can call `harness.autonomy` via
`/v1/rpc`; see [Ultra Autonomy Surfaces](./docs/ultra-autonomy-surfaces.md).

### Dashboard OIDC

`hermes-http` supports a Rust-native dashboard OIDC mode while preserving
`HERMES_HTTP_API_KEY` bearer access for machine clients.

Minimum OIDC env:

```bash
HERMES_DASHBOARD_AUTH_PROVIDER=oidc
HERMES_DASHBOARD_OIDC_ISSUER=https://issuer.example
HERMES_DASHBOARD_OIDC_CLIENT_ID=hermes-dashboard
HERMES_DASHBOARD_SESSION_SECRET='replace-with-strong-random-secret'
```

Optional env includes `HERMES_DASHBOARD_OIDC_CLIENT_SECRET`,
`HERMES_DASHBOARD_OIDC_REDIRECT_URI`, `HERMES_DASHBOARD_OIDC_SCOPES`,
`HERMES_DASHBOARD_OIDC_ALLOWED_EMAILS`, `HERMES_DASHBOARD_OIDC_ALLOWED_DOMAINS`,
`HERMES_DASHBOARD_COOKIE_SECURE`, and explicit authorization/token/JWKS endpoint
overrides.

OpenHuman runbooks and matrices:
- `docs/implementation/openhuman-p0-p1-runbook.md`
- `docs/implementation/openhuman-p0-p1-surface-matrix.md`
- `docs/implementation/openhuman-p2a-p2b-runbook.md`
- `docs/implementation/openhuman-p2a-p2b-surface-matrix.md`
- `docs/implementation/openhuman-p3-swarms-runbook.md`
- `docs/implementation/openhuman-p3-swarms-surface-matrix.md`

### Security Posture

- Skill content security scanning blocks dangerous patterns and restricted URL targets
- Skill guard modes: `strict` (default), `relaxed` (only blocks destructive `rm` ops), `off`
- Policy-controlled tool execution modes: `off`, `audit` (records what it would block and lets the call run), `simulate`, `enforce`
- Tool policy presets: `strict`, `balanced`, `dev`, `relaxed`
- Safe defaults apply across every entry point, including the `reformed` CLI: with `HERMES_SKILL_GUARD_MODE` and `HERMES_GUARD_MODE` unset or empty, the skill guard defaults to `strict`; with `HERMES_TOOL_POLICY_PRESET` and `HERMES_TOOL_POLICY_MODE` unset or empty, tool policy defaults to the `relaxed` preset in `enforce` mode. Set those variables explicitly to opt into `off`, `dev`, or `audit` mode; the CLI preserves any value you configure.
- Sensitive field redaction in traces/log surfaces
- Loaded secret values are matched exactly, whatever their shape. A loaded secret is the value of an environment variable whose name names a credential (`*_API_KEY`, `*_TOKEN`, `*_SECRET`, `*PASSWORD`, `*_PASS`, `*_AUTH`, `Authorization` and similar; not `*_PATH`, `*_FILE`, `*_URL` or `*_ID`), whether it came from the profile's `.env`, a vault or the shell, or a credential-named value in `config.yaml`. Values under 8 characters, short words, paths, `${VAR}` references and documented placeholders such as `not-needed` or `lm-studio` do not count. Tool output and redacted text show `***` in place of the value, so a file read through a tool shows `***` and writing it back whole would store `***`. A tool call whose arguments contain the value is refused, naming the variable or config key but not the value. There is no allow-list: to use such a value in a tool call on purpose, rename or unset the variable, or move the value out of the credential-named key. Encoded or split copies are not matched, and tokens held only in the auth stores are covered by shape redaction alone.
- Guardrails for path traversal, unsafe file ops, and runtime boundary violations

Operator runtime overrides (env):

- `HERMES_SKILL_GUARD_MODE=relaxed`
- `HERMES_SKILL_LOAD_GUARD_MODE=relaxed` (scan mode for skills already on disk when loaded for use; `strict`, `relaxed` or `off`, unknown values mean `strict`; when unset, loading follows `HERMES_SKILL_GUARD_MODE`, which still governs install and creation)
- `HERMES_TOOL_POLICY_PRESET=relaxed`
- `HERMES_MAX_TURNS_UNLIMITED=1` (or set `max_turns: 0` in config/profile)
- `HERMES_FORCE_RUNTIME_AUTH_REFRESH=1`
- `HERMES_AUTH_REFRESH_MAX_RETRIES=6`

### Upstream Sync and Parity Upkeep

Reformed Agent synchronises upstream changes through a review queue.

- Upstream source of truth: `NousResearch/hermes-agent`
- Fetch/sync tooling:
  - `scripts/sync-upstream.sh`
  - `scripts/upstream_webhook_sync.py`
- Parity artifacts:
  - `docs/parity/`
  - `.sync-reports/`


### Architecture Map

Primary Rust workspace crates:

- `crates/hermes-agent`: agent loop, memory orchestration, provider control
- `crates/hermes-tools`: tool registry and execution backends
- `crates/hermes-cli`: CLI/TUI, setup, model/personality switching, operator commands
- `crates/hermes-gateway`: gateway adapters and live runtime paths
- `crates/hermes-skills`: skill storage, guardrails, hub and registry pathways
- `crates/hermes-mcp`: MCP transport/client/server support
- `crates/hermes-config`: config model and runtime loading
- `crates/hermes-telemetry`: tracing and metrics surfaces

## Credits

Canonical/official upstream references:

- Upstream (official): https://github.com/NousResearch/hermes-agent
- Earlier Rust fork archive: https://github.com/sheawinkler/hermes-agent-rs-fork
- Reformed Agent (this repository): https://github.com/yungSNAT/reformed-agent

Tools used in Reformed Agent workflows:

- OpenAI skills repository: https://github.com/openai/skills
- Anthropic skills repository: https://github.com/anthropics/skills
- VoltAgent skills aggregation: https://github.com/VoltAgent/awesome-agent-skills
- Ratatui (TUI foundation): https://github.com/ratatui/ratatui
- tui-textarea (composer/editor behavior): https://github.com/rhysd/tui-textarea

Additional ownership, provenance, and credit notes are maintained in [UPSTREAM_ATTRIBUTION.md](./UPSTREAM_ATTRIBUTION.md).

The banner's lettering uses Cascadia Mono and Besley glyphs (SIL OFL 1.1); its anvil emblem is hand-drawn pixel art.

## Licence

Distributed under the MIT License. See [LICENSE](./LICENSE), [NOTICE](./NOTICE) and [UPSTREAM_ATTRIBUTION.md](./UPSTREAM_ATTRIBUTION.md).

---

<p align="center"><sub>Post tenebras lux.<br>Made by <a href="https://github.com/yungSNAT">yungSNAT</a>. <i>Ad gloriam eius, non meam.</i></sub></p>
