//! Choose the revision from the Actions API, never from a PR artifact.
use super::{command, sha, Result};
use std::env;

const REPO: &str = "repos/yungSNAT/reformed-agent";
const READY: &str = ".github/workflows/ci-ready.yml";
const HEAD: &str = ".github/workflows/sonar-pr.yml";

const RUN: &str = r#".head_sha as $sha |
  [.id,.repository.full_name,.repository.id,.conclusion,.event,.path,.head_sha,
   .head_repository.id,.head_repository.owner.login,.head_branch,
   ([.pull_requests[]? | select(.head.sha==$sha) | .base.sha] | unique | join(","))] | @tsv"#;
const PULLS: &str = r#".[] | [.number,.state,.draft,.head.repo.id,.head.ref,.head.sha,
  .base.repo.id,.base.ref,.base.sha] | @tsv"#;

fn number(s: &str) -> bool {
    s.parse::<u64>().is_ok_and(|n| n > 0) && s.bytes().all(|b| b.is_ascii_digit())
}

fn branch(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c))
}

struct Run<'a> {
    repo: &'a str,
    fork: &'a str,
    head: &'a str,
    branch: &'a str,
    base: &'a str,
    path: &'a str,
}

pub(super) fn select(
    id: &str,
    rehearsal: bool,
    get: impl Fn(&[&str]) -> Result<String>,
) -> Result<Option<String>> {
    if !number(id) {
        return Err("invalid run id".into());
    }
    let response = get(&[&format!("{REPO}/actions/runs/{id}"), "--jq", RUN])?;
    let fields: Vec<_> = response.trim_end_matches('\n').split('\t').collect();
    let [run_id, "yungSNAT/reformed-agent", repo, "success", event, path, head, fork, owner, name, base] =
        fields[..]
    else {
        return Err("unexpected or unsuccessful workflow run".into());
    };
    if id != run_id || !number(repo) || !number(fork) || !sha(head) || !matches!(path, READY | HEAD)
    {
        return Err("unverified coverage producer".into());
    }
    match event {
        "push" if path == READY && name == "main" && repo == fork => {
            let tip = get(&[&format!("{REPO}/branches/main"), "--jq", ".commit.sha"])?;
            if !sha(tip.trim()) {
                return Err("missing main revision".into());
            }
            Ok((tip.trim() == head).then(|| format!("sha={head}")))
        }
        "pull_request" if branch(owner) && branch(name) => {
            // GitHub can omit the PR array for forks. Match the authoritative
            // head repository, branch and commit, even during a manual replay.
            let pulls = get(&[
                &format!("{REPO}/pulls"),
                "--method",
                "GET",
                "--paginate",
                "-f",
                "state=all",
                "-f",
                &format!("head={owner}:{name}"),
                "-F",
                "per_page=100",
                "--jq",
                PULLS,
            ])?;
            let run = Run {
                repo,
                fork,
                head,
                branch: name,
                base,
                path,
            };
            run.match_pull(&pulls, rehearsal, get)
        }
        _ => Err("unsupported event or head".into()),
    }
}

impl Run<'_> {
    fn match_pull(
        &self,
        prs: &str,
        rehearsal: bool,
        get: impl Fn(&[&str]) -> Result<String>,
    ) -> Result<Option<String>> {
        let mut selected = None;
        for line in prs.lines() {
            let fields: Vec<_> = line.split('\t').collect();
            let [id, state, draft, fork, name, head, repo, base, comparison] = fields[..] else {
                return Err("invalid pull request metadata".into());
            };
            if (state != "open" && !rehearsal)
                || head != self.head
                || name != self.branch
                || fork != self.fork
                || repo != self.repo
            {
                continue;
            }
            if selected.is_some()
                || !number(id)
                || !branch(base)
                || !sha(comparison)
                || !matches!(draft, "true" | "false")
            {
                return Err("ambiguous or invalid pull request".into());
            }
            selected = Some((id, draft, base, comparison));
        }
        let Some((id, draft, base, comparison)) = selected else {
            return Ok(None);
        };
        // CI (ready) measures a merge. Reuse that report only when its
        // base was already in the head. Forks and drafts build the head.
        let compare = if rehearsal && self.path == READY {
            Some(comparison)
        } else if !rehearsal && draft == "false" && self.repo == self.fork {
            Some(self.base)
        } else {
            None
        };
        let producer = match compare {
            Some(commit) if sha(commit) => {
                let path = format!("{REPO}/compare/{commit}...{}", self.head);
                // The workspace report does not include this standalone reader.
                let reuse = r#".behind_by == 0 and all(.files[]; .filename |
                  (startswith(".github/sonar/") and endswith(".rs")) | not)"#;
                match get(&[&path, "--jq", reuse])?.trim() {
                    "true" => READY,
                    "false" => HEAD,
                    _ => return Err("invalid comparison result".into()),
                }
            }
            Some(_) => return Err("missing build base".into()),
            None => HEAD,
        };
        Ok((producer == self.path).then(|| {
            format!(
                "number={id}\nbranch={}\nbase={base}\ncomparison={comparison}\nsha={}",
                self.branch, self.head
            )
        }))
    }
}

pub(super) fn resolve() -> Result<()> {
    let mode = env::var("MODE")?;
    if !matches!(mode.as_str(), "verify" | "live") {
        return Err("expected verify or live mode".into());
    }
    let manual = env::var("GITHUB_EVENT_NAME")? == "workflow_dispatch";
    let target = select(&env::var("RUN_ID")?, manual && mode == "verify", |args| {
        command("gh", &[&["api"][..], args].concat())
    })?;
    match target {
        Some(value) => println!("{value}"),
        None if manual => return Err("no eligible revision for the requested run".into()),
        None => eprintln!("No current target for this producer"),
    }
    Ok(())
}
