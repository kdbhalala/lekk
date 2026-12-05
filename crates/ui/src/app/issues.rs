//! New worktree from issue: pick an open GitHub, Linear or Jira issue; Lekk creates a branch named
//! from it and opens a new agent there with the issue as the first prompt.

use gpui::{div, prelude::*, px, Context, Div};
use serde_json::{json, Value};

use super::management::Dialog;
use super::theme::{self, c, hint};
use super::Lekk;

/// Issues whose key or title holds every word of `filter`.
pub(super) fn matching<'a>(list: &'a [Value], filter: &str) -> Vec<(usize, &'a Value)> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    list.iter().enumerate().filter(|(_, i)| {
        let text = format!("{} {}", i["key"].as_str().unwrap_or(""), i["title"].as_str().unwrap_or("")).to_lowercase();
        words.iter().all(|w| text.contains(w))
    }).collect()
}

impl Lekk {
    pub(super) fn open_issues(&mut self, repo: String, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Issues { repo: repo.clone(), list: Vec::new(), notes: Vec::new(),
            filter: String::new(), busy: true, error: String::new() });
        self.call(json!({"cmd":"issue_list","repo":repo}), cx, |v, reply, cx| {
            if let Some(Dialog::Issues { list, notes, busy, error, .. }) = &mut v.dialog {
                *busy = false;
                match reply {
                    Ok(r) => {
                        *list = r["issues"].as_array().cloned().unwrap_or_default();
                        *notes = r["notes"].as_array().into_iter().flatten()
                            .filter_map(|n| n.as_str().map(str::to_owned)).collect();
                    }
                    Err(e) => *error = e,
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Create the issue's branch as a worktree, then open a new agent there with the issue as its prompt.
    pub(super) fn pick_issue(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Dialog::Issues { repo, list, busy, error, .. }) = &mut self.dialog else { return };
        let Some(issue) = list.get(index).cloned().filter(|_| !*busy) else { return };
        *busy = true;
        error.clear();
        let req = json!({"cmd":"worktree_create","repo":repo,"branch":issue["branch"]});
        let host = ui::machines::host_of(repo).map(str::to_owned);
        self.call(req, cx, move |v, reply, cx| {
            match reply {
                Ok(r) => {
                    let path = r["worktree"].as_str().unwrap_or_default();
                    let path = host.map_or(path.to_owned(), |h| format!("{h}:{path}"));
                    v.dialog = None;
                    v.refresh(cx);
                    v.new_agent_at(path, issue["prompt"].as_str().unwrap_or_default().to_owned(), cx);
                }
                Err(e) => if let Some(Dialog::Issues { busy, error, .. }) = &mut v.dialog {
                    *busy = false;
                    *error = e;
                },
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn issues_body(&self, list: &[Value], notes: &[String], filter: &str, busy: bool, error: &str, cx: &mut Context<Self>) -> Div {
        let shown = matching(list, filter);
        let mut rows = div().id("issue-list").flex().flex_col().max_h(px(340.)).overflow_y_scroll();
        for (i, issue) in &shown {
            let i = *i;
            let source = match issue["source"].as_str() { Some("linear") => "Linear", Some("jira") => "Jira", _ => "GitHub" };
            rows = rows.child(div().id(("issue", i)).flex().items_center().gap_2().px_2().py_1().rounded_md()
                .cursor_pointer().hover(|d| d.bg(c(theme::HOVER)))
                .child(div().flex_shrink_0().w(px(56.)).text_xs().text_color(c(theme::MUTED)).child(source))
                .child(div().flex_shrink_0().font_family(theme::MONO).text_xs().child(issue["key"].as_str().unwrap_or("").to_owned()))
                .child(div().flex_1().min_w_0().truncate().child(issue["title"].as_str().unwrap_or("").to_owned()))
                .on_click(cx.listener(move |v, _, _, cx| v.pick_issue(i, cx))));
        }
        let status = if busy && list.is_empty() { Some("Loading issues…") }
            else if busy { Some("Creating worktree…") }
            else if shown.is_empty() { Some("No open issues match.") }
            else { None };
        div().flex().flex_col().gap_2()
            .child(theme::title("New worktree from issue"))
            .child(hint("Creates a branch named from the issue and starts an agent with the issue as its first prompt."))
            .child(theme::field(filter, "Filter by number or title", true))
            .child(rows)
            .when_some(status, |d, s| d.child(hint(s)))
            .children(notes.iter().map(|n| hint(n.clone()).text_xs()))
            .when(!error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(error.to_owned())))
    }
}

#[cfg(test)]
mod tests {
    use super::matching;
    use serde_json::json;

    #[test]
    fn the_filter_matches_key_and_title_words() {
        let list = vec![json!({"key":"42","title":"Crash on start"}), json!({"key":"APP-7","title":"Dark mode"})];
        assert_eq!(matching(&list, "").len(), 2);
        assert_eq!(matching(&list, "app dark")[0].0, 1);
        assert_eq!(matching(&list, "42 crash")[0].0, 0);
        assert!(matching(&list, "missing").is_empty());
    }
}
