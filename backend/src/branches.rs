//! Which branch of each repository an environment follows. The watcher and the webhook share it.

use crate::{
    github::{self, Branches},
    models::repo,
};

/// The branch of one repository that an environment follows, if any.
///
/// The environment's own branch when the repository has it. Production otherwise uses the branch
/// configured for the repository. Staging and development do so only when their branch lives in
/// another repository of the project: if it is in none (never made, or deleted) they keep the code
/// they have instead of silently switching to something else.
pub fn followed<'a>(
    env_branch: &'a str,
    production: bool,
    repo_branch: &'a str,
    in_this_repo: bool,
    in_any_repo: bool,
) -> Option<&'a str> {
    if in_this_repo {
        Some(env_branch)
    } else if production || in_any_repo {
        Some(repo_branch)
    } else {
        None
    }
}

/// The branches of every repository, or why one of them could not be read.
pub async fn heads_of(repos: &[repo::Model]) -> Result<Vec<Branches>, String> {
    let mut all = Vec::with_capacity(repos.len());
    for r in repos {
        let heads = github::branches(&r.repo_url, r.token.as_deref())
            .await
            .map_err(|e| format!("{}: {e}", r.repo_url))?;
        all.push(heads);
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::followed;

    #[test]
    fn a_missing_branch_only_moves_production() {
        assert_eq!(followed("testing", false, "main", true, true), Some("testing"));
        // Staging whose branch exists nowhere keeps its code.
        assert_eq!(followed("testing", false, "main", false, false), None);
        // With several repositories, the ones without the branch use their own.
        assert_eq!(followed("testing", false, "main", false, true), Some("main"));
        assert_eq!(followed("main", true, "19.0", false, false), Some("19.0"));
    }
}
