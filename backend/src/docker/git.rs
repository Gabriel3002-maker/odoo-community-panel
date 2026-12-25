//! Commit and push of files edited on the server, from the environment's checkout.

use super::{Orchestrator, GIT_IMAGE};
use bollard::errors::Error;
use std::time::Duration;
use uuid::Uuid;

// Exit codes: 6 there is no checkout.
pub(super) const CHANGES_SCRIPT: &str = concat!(
    git_safe_config!(),
    r#"cd "/mnt/extra-addons/$DIR" 2>/dev/null && [ -d .git ] || exit 6
safe_config .
git -c core.fileMode=false -c core.fsmonitor=false status --porcelain -z -uall --no-renames | tr '\0' '\n' | sed 's/^/CHANGE /'"#
);

// Exit codes: 5 a chosen file changed on GitHub, 6 the branch cannot be read, 7 nothing to commit,
// 8 the push was rejected. The checkout may be behind GitHub; the commit always goes on top of it.
pub(super) const COMMIT_SCRIPT: &str = concat!(
    "set -e\n",
    git_safe_config!(),
    r#"cd "/mnt/extra-addons/$DIR"
safe_config .
G="git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.fileMode=false -c core.quotepath=false --literal-pathspecs"
HDR=""
if [ -n "$GIT_TOKEN" ]; then
  HDR="Authorization: Basic $(printf 'x-access-token:%s' "$GIT_TOKEN" | base64 | tr -d '\n')"
fi
# The URL comes from the panel, never from the checkout's own configuration.
remote() { verb=$1; shift; $G -c "http.extraheader=$HDR" "$verb" "$@"; }
remote fetch -q --depth 1 "$REPO_URL" "refs/heads/$BRANCH" || exit 6
NEW=$($G rev-parse FETCH_HEAD)
OLD=$($G rev-parse HEAD)
printf '%s\n' "$FILES" > /tmp/files
while IFS= read -r f; do
  $G diff --quiet "$OLD" "$NEW" -- "$f" || { echo "CONFLICT $f"; exit 5; }
done < /tmp/files
if [ "$OLD" != "$NEW" ]; then
  # Bring in what others pushed to files that were not edited here.
  $G diff --name-only --no-renames "$OLD" "$NEW" > /tmp/remote
  while IFS= read -r x; do
    if $G diff --quiet "$OLD" -- "$x"; then
      if $G cat-file -e "$NEW:$x" 2>/dev/null; then $G checkout -q "$NEW" -- "$x"; else rm -f -- "$x"; fi
    fi
  done < /tmp/remote
  $G reset -q "$NEW"
fi
while IFS= read -r f; do $G add -A -- "$f"; done < /tmp/files
if $G diff --cached --quiet; then exit 7; fi
$G -c user.name="$AUTHOR_NAME" -c user.email="$AUTHOR_EMAIL" commit -q -m "$MESSAGE"
if ! remote push -q "$REPO_URL" "HEAD:refs/heads/$BRANCH"; then
  $G reset -q "$NEW"
  exit 8
fi
echo "SHA $($G rev-parse HEAD)""#
);

pub struct Commit<'a> {
    pub dir: &'a str,
    pub repo_url: &'a str,
    pub branch: &'a str,
    pub token: &'a str,
    pub files: &'a [String],
    pub message: &'a str,
    pub author_name: &'a str,
    pub author_email: &'a str,
}

impl Orchestrator {
    async fn git_helper(&self, name: &str, env: Vec<String>, script: &str) -> Result<(i64, String), Error> {
        let short = Uuid::new_v4().simple().to_string()[..8].to_string();
        self.run_helper(
            &format!("odoo-{name}-git-{short}"),
            GIT_IMAGE,
            env,
            script,
            vec![format!("{}:/mnt/extra-addons", super::addons_volume(name))],
            Duration::from_secs(300),
        )
        .await
    }

    /// Uncommitted files of one repo as (status, path); `None` when it is not checked out.
    pub async fn git_changes(&self, name: &str, dir: &str) -> Result<Option<Vec<(String, String)>>, Error> {
        let (code, out) = self
            .git_helper(name, vec![format!("DIR={dir}")], CHANGES_SCRIPT)
            .await?;
        if code != 0 {
            return Ok(None);
        }
        let changes = out
            .lines()
            .filter_map(|l| l.strip_prefix("CHANGE "))
            .filter(|l| l.len() > 3)
            .filter_map(|l| Some((l.get(..2)?.trim().to_string(), l.get(3..)?.to_string())))
            .filter(|(_, path)| !path.contains("__pycache__/") && !path.ends_with(".pyc"))
            .collect();
        Ok(Some(changes))
    }

    pub async fn git_commit(&self, name: &str, c: Commit<'_>) -> Result<(i64, String), Error> {
        let env = vec![
            format!("DIR={}", c.dir),
            format!("REPO_URL={}", c.repo_url),
            format!("BRANCH={}", c.branch),
            format!("GIT_TOKEN={}", c.token),
            format!("FILES={}", c.files.join("\n")),
            format!("MESSAGE={}", c.message),
            format!("AUTHOR_NAME={}", c.author_name),
            format!("AUTHOR_EMAIL={}", c.author_email),
            "GIT_TERMINAL_PROMPT=0".to_string(),
        ];
        self.git_helper(name, env, COMMIT_SCRIPT).await
    }
}
