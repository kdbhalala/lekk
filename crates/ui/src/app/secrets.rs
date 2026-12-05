//! Settings rows for secrets the daemon keeps in the Keychain. The UI never reads a value back:
//! it only learns whether each one is set.

use gpui::{div, prelude::*, Context, Div, KeyDownEvent};
use serde_json::json;

use ui::edit::{edit, Edit};
use super::theme::{self, button, ghost, hint, primary};
use super::Lekk;

impl Lekk {
    pub(super) fn load_secrets(&mut self, cx: &mut Context<Self>) {
        self.call(json!({"cmd":"secret_status"}), cx, |v, result, cx| {
            if let Ok(value) = result {
                v.secrets = value["secrets"].clone();
                cx.notify();
            }
        });
    }

    fn save_secret(&mut self, name: String, value: String, cx: &mut Context<Self>) {
        self.settings_error.clear();
        self.call(json!({"cmd":"secret_set","name":name,"value":value}), cx, |v, result, cx| {
            match result {
                Ok(value) => {
                    v.secrets = value["secrets"].clone();
                    v.secret_edit = None;
                }
                Err(e) => v.settings_error = e,
            }
            cx.notify();
        });
    }

    /// Typing into the open secret field. Returns false when no field is open.
    pub(super) fn secret_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some((name, text)) = &mut self.secret_edit else { return false };
        let k = &ev.keystroke;
        if k.key == "v" && k.modifiers.platform {
            if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                text.push_str(value.trim());
            }
            cx.notify();
            return true;
        }
        match edit(text, &k.key, k.key_char.as_deref(), k.modifiers.shift, k.modifiers.platform || k.modifiers.control, false) {
            Edit::Submit => {
                let (name, text) = (name.clone(), text.clone());
                self.save_secret(name, text, cx);
            }
            Edit::Changed => cx.notify(),
            Edit::Ignored if k.key == "escape" => {
                self.secret_edit = None;
                cx.notify();
            }
            Edit::Ignored => {}
        }
        true
    }

    /// A row control for secret `name`: Set or Not set, then Set…/Clear, or a masked field while editing.
    pub(super) fn secret_control(&self, name: &'static str, placeholder: &'static str, cx: &mut Context<Self>) -> Div {
        if let Some((_, text)) = self.secret_edit.as_ref().filter(|(n, _)| n == name) {
            let masked = "•".repeat(text.chars().count().min(40));
            return div().flex().items_center().gap_2()
                .child(theme::field(&masked, placeholder, true).w(gpui::px(240.)).truncate())
                .child(primary("Save").id(format!("{name}-save")).on_click(cx.listener(move |v, _, _, cx| {
                    let text = v.secret_edit.take().map(|(_, t)| t).unwrap_or_default();
                    v.secret_edit = Some((name.into(), text.clone()));
                    v.save_secret(name.into(), text, cx);
                })))
                .child(ghost("Cancel").id(format!("{name}-cancel")).on_click(cx.listener(|v, _, _, cx| {
                    v.secret_edit = None;
                    cx.notify();
                })));
        }
        let set = self.secrets[name].as_bool().unwrap_or(false);
        div().flex().items_center().gap_2()
            .child(hint(if set { "Set" } else { "Not set" }.to_owned()))
            .when(set, |d| d.child(ghost("Clear").id(format!("{name}-clear")).on_click(
                cx.listener(move |v, _, _, cx| v.save_secret(name.into(), String::new(), cx)))))
            .child(button(if set { "Replace…" } else { "Set…" }).id(format!("{name}-set")).on_click(
                cx.listener(move |v, _, _, cx| {
                    v.secret_edit = Some((name.into(), String::new()));
                    cx.notify();
                })))
    }
}
