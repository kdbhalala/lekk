//! Automations: a saved prompt, agent kind and worktree that launchd starts on a schedule.
//! The list lives in the settings; saving it makes the daemon write the launchd plists.

use gpui::{div, prelude::*, px, Context, Div, FontWeight, MouseButton};
use serde_json::{json, Value};
use ui::machines::host_of;

use super::management::Dialog;
use super::theme::{self, c, ghost, hint, segment, toggle};
use super::Lekk;

const EVERY: [(&str, &str); 4] = [("Hourly", "hour"), ("Daily", "day"), ("Weekdays", "weekdays"), ("Weekly", "week")];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// The new-automation form inside the Automations dialog.
pub(super) struct AutoForm {
    pub(super) name: String,
    pub(super) prompt: String,
    pub(super) on_prompt: bool,
    kind: String,
    worktree: String,
    every: &'static str,
    hour: u64,
    minute: u64,
    weekday: u64,
    error: String,
}

/// "Daily at 09:30" and the like.
fn describe(s: &Value) -> String {
    let n = |k: &str| s[k].as_u64().unwrap_or(0);
    let at = format!("{:02}:{:02}", n("hour"), n("minute"));
    match s["every"].as_str() {
        Some("hour") => format!("Every hour at :{:02}", n("minute")),
        Some("weekdays") => format!("Weekdays at {at}"),
        Some("week") => format!("Every {} at {at}", DAYS.get(n("weekday") as usize).unwrap_or(&"Mon")),
        _ => format!("Daily at {at}"),
    }
}

/// "Last run 5 min ago" from unix seconds.
fn ago(then: u64, now: u64) -> String {
    match now.saturating_sub(then) {
        s if s < 60 => "Last run just now".into(),
        s if s < 3600 => format!("Last run {} min ago", s / 60),
        s if s < 86_400 => format!("Last run {} h ago", s / 3600),
        s => format!("Last run {} d ago", s / 86_400),
    }
}

fn folder(path: &str) -> &str {
    path.rsplit('/').find(|p| !p.is_empty()).unwrap_or(path)
}

impl Lekk {
    fn automations(&self) -> Vec<Value> {
        self.preferences["automations"].as_array().cloned().unwrap_or_default()
    }

    fn save_automations(&mut self, list: Vec<Value>, cx: &mut Context<Self>) {
        self.preferences["automations"] = json!(list);
        self.save_preferences(json!({"automations": list}), cx);
        cx.notify();
    }

    pub(super) fn open_automations(&mut self, cx: &mut Context<Self>) {
        let worktree = self.selected_agent().map(|a| a.worktree.clone())
            .filter(|w| host_of(w).is_none())
            .or_else(|| self.worktrees.iter().find(|w| host_of(&w.path).is_none()).map(|w| w.path.clone()))
            .unwrap_or_default();
        let kind = self.preferences["default_kind"].as_str().unwrap_or("claude").to_owned();
        self.dialog = Some(Dialog::Automations(Box::new(AutoForm {
            name: String::new(), prompt: String::new(), on_prompt: false, kind, worktree,
            every: "day", hour: 9, minute: 0, weekday: 1, error: String::new(),
        })));
        cx.notify();
    }

    pub(super) fn add_automation(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Automations(f)) = &mut self.dialog else { return };
        let (name, prompt) = (f.name.trim().to_owned(), f.prompt.trim().to_owned());
        f.error = if name.is_empty() { "Type a name.".into() }
            else if prompt.is_empty() { "Type the prompt the agent starts with.".into() }
            else if f.worktree.is_empty() { "Choose a worktree.".into() }
            else { String::new() };
        if !f.error.is_empty() {
            f.on_prompt = !name.is_empty();
            return cx.notify();
        }
        let entry = json!({
            "id": format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())),
            "name": name, "prompt": prompt, "kind": f.kind, "worktree": f.worktree, "enabled": true,
            "schedule": {"every": f.every, "hour": f.hour, "minute": f.minute, "weekday": f.weekday},
        });
        f.name.clear();
        f.prompt.clear();
        f.on_prompt = false;
        let mut list = self.automations();
        list.push(entry);
        self.save_automations(list, cx);
    }

    fn edit_form(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut AutoForm)) {
        if let Some(Dialog::Automations(f)) = &mut self.dialog {
            change(f);
            cx.notify();
        }
    }

    /// The saved automations, then the form for a new one.
    pub(super) fn automations_body(&self, f: &AutoForm, cx: &mut Context<Self>) -> Div {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut list = div().id("automation-list").flex().flex_col().max_h(px(180.)).overflow_y_scroll();
        for (i, a) in self.automations().into_iter().enumerate() {
            let on = a["enabled"].as_bool().unwrap_or(false);
            let id = a["id"].as_str().unwrap_or_default().to_owned();
            let mut detail = format!("{} · {} · {}", describe(&a["schedule"]),
                self.kinds.iter().find(|k| a["kind"] == k.id.as_str()).map_or(a["kind"].as_str().unwrap_or(""), |k| k.label.as_str()),
                folder(a["worktree"].as_str().unwrap_or("")));
            if let Some(t) = a["last_run"].as_u64() {
                detail = format!("{detail} · {}", ago(t, now));
            }
            list = list.child(div().flex().items_center().gap_2().py_1().border_b_1().border_color(c(theme::BORDER))
                .child(toggle(on).id(("auto-on", i)).on_click(cx.listener(move |v, _, _, cx| {
                    let mut list = v.automations();
                    list[i]["enabled"] = json!(!on);
                    v.save_automations(list, cx);
                })))
                .child(div().flex().flex_col().flex_1().min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(a["name"].as_str().unwrap_or("").to_owned()))
                    .child(hint(detail).text_xs().truncate()))
                .child(ghost("Run now").id(("auto-run", i)).on_click(cx.listener(move |v, _, _, cx| {
                    v.call(json!({"cmd":"automation_run","id":id}), cx, |v, result, cx| {
                        if let (Err(e), Some(Dialog::Automations(f))) = (result, &mut v.dialog) {
                            f.error = e;
                            cx.notify();
                        }
                    });
                })))
                .child(ghost("Delete").id(("auto-del", i)).on_click(cx.listener(move |v, _, _, cx| {
                    let mut list = v.automations();
                    list.remove(i);
                    v.save_automations(list, cx);
                }))));
        }
        let pick = |on: bool| cx.listener(move |v, _: &gpui::MouseDownEvent, _, cx| v.edit_form(cx, |f| f.on_prompt = on));
        let mut kinds = div().flex().flex_wrap().gap_1();
        for k in self.kinds.iter().filter(|k| k.installed && k.id != "shell") {
            let id = k.id.clone();
            kinds = kinds.child(segment(&k.label, k.id == f.kind).id(format!("auto-kind-{id}")).text_xs()
                .border_1().border_color(c(theme::BORDER))
                .on_click(cx.listener(move |v, _, _, cx| v.edit_form(cx, |f| f.kind = id.clone()))));
        }
        let mut trees = div().id("auto-trees").flex().flex_wrap().gap_1().max_h(px(64.)).overflow_y_scroll();
        for w in self.worktrees.iter().filter(|w| host_of(&w.path).is_none()) {
            let path = w.path.clone();
            trees = trees.child(segment(&format!("{} · {}", folder(&w.repo), w.label()), w.path == f.worktree)
                .id(format!("auto-tree-{}", w.path)).text_xs().border_1().border_color(c(theme::BORDER))
                .on_click(cx.listener(move |v, _, _, cx| v.edit_form(cx, |f| f.worktree = path.clone()))));
        }
        let mut every = theme::segments();
        for (label, id) in EVERY {
            every = every.child(segment(label, f.every == id).id(format!("auto-every-{id}"))
                .on_click(cx.listener(move |v, _, _, cx| v.edit_form(cx, |f| f.every = id))));
        }
        let step = |key: &'static str, label: String, down: fn(&mut AutoForm), up: fn(&mut AutoForm)| theme::segments().items_center()
            .child(segment("−", false).id(format!("auto-{key}-down")).on_click(cx.listener(move |v, _, _, cx| v.edit_form(cx, down))))
            .child(div().w(px(36.)).flex().justify_center().child(label))
            .child(segment("+", false).id(format!("auto-{key}-up")).on_click(cx.listener(move |v, _, _, cx| v.edit_form(cx, up))));
        let mut when = div().flex().flex_wrap().items_center().gap_2().child(every);
        if f.every != "hour" {
            when = when.child(step("hour", format!("{:02}", f.hour), |f| f.hour = (f.hour + 23) % 24, |f| f.hour = (f.hour + 1) % 24));
        }
        when = when.child(step("minute", format!(":{:02}", f.minute), |f| f.minute = (f.minute + 55) % 60, |f| f.minute = (f.minute + 5) % 60));
        if f.every == "week" {
            when = when.child(step("day", DAYS[f.weekday as usize].into(), |f| f.weekday = (f.weekday + 6) % 7, |f| f.weekday = (f.weekday + 1) % 7));
        }
        let label = |t: &str| div().text_xs().text_color(c(theme::MUTED)).pt_1().child(t.to_owned());
        div().flex().flex_col().gap_2()
            .child(theme::title("Automations"))
            .child(hint("launchd starts each one on its schedule, also when Lekk is closed. Each run starts a new agent."))
            .when(!self.automations().is_empty(), |d| d.child(list))
            .child(div().flex().gap_2().pt_1()
                .child(theme::field(&f.name, "Name", !f.on_prompt).id("auto-name").w(px(180.))
                    .on_mouse_down(MouseButton::Left, pick(false)))
                .child(theme::field(&f.prompt, "Prompt the agent starts with", f.on_prompt).id("auto-prompt")
                    .flex_1().min_w_0().on_mouse_down(MouseButton::Left, pick(true))))
            .child(label("Agent")).child(kinds)
            .child(label("Worktree")).child(trees)
            .child(label("Schedule")).child(when)
            .when(!f.error.is_empty(), |d| d.child(div().text_color(c(theme::RED)).child(f.error.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_and_run_times_read_as_words() {
        assert_eq!(describe(&json!({"every":"hour","minute":5})), "Every hour at :05");
        assert_eq!(describe(&json!({"every":"day","hour":9,"minute":30})), "Daily at 09:30");
        assert_eq!(describe(&json!({"every":"week","hour":18,"minute":0,"weekday":5})), "Every Fri at 18:00");
        assert_eq!(ago(1000, 1030), "Last run just now");
        assert_eq!(ago(0, 7200), "Last run 2 h ago");
        assert_eq!(folder("/src/app/"), "app");
    }
}
