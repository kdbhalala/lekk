//! Issue trackers for "New worktree from issue".

use super::*;
use crate::{issues, secrets};

impl Daemon {
    /// Issues from every source that is set up. A failing source adds a note, not an error.
    pub(super) fn issue_list(&self, repo: &Path) -> Result<Value, String> {
        let data = self.config.lock().unwrap().as_deref().and_then(Path::parent).map(Path::to_path_buf);
        let secret = |name| data.as_deref().and_then(|d| secrets::get(d, name));
        let mut found = Vec::new();
        let mut notes = Vec::new();
        let mut add = |result: Result<Vec<Value>, String>| match result {
            Ok(list) => found.extend(list),
            Err(e) => notes.push(e),
        };
        add(issues::github(repo));
        if let Some(token) = secret("linear_token") {
            add(issues::linear(&token));
        }
        if let (Some(site), Some(credential)) = (secret("jira_site"), secret("jira_token")) {
            add(issues::jira(&site, &credential));
        }
        Ok(json!({"issues": found, "notes": notes}))
    }
}
