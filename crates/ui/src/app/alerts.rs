use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use std::ffi::{c_char, CStr, CString};
use std::sync::OnceLock;
use ui::agents::AgentRow;

extern "C" {
    fn lekk_alert_init(select: extern "C" fn(*const c_char));
    fn lekk_alert(id: *const c_char, title: *const c_char, body: *const c_char, selected: bool, sound: bool);
    fn lekk_badge(count: usize);
}
static CLICKS: OnceLock<UnboundedSender<String>> = OnceLock::new();
extern "C" fn clicked(id: *const c_char) {
    let id = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
    if let Some(tx) = CLICKS.get() {
        let _ = tx.unbounded_send(id);
    }
}
pub(super) fn init() -> UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded();
    let _ = CLICKS.set(tx);
    unsafe { lekk_alert_init(clicked) };
    rx
}
pub(super) fn waiting(agent: &AgentRow, selected: bool, sound: bool) {
    let args = [
        agent.id.clone(),
        format!("{} needs your input", agent.label()),
        format!("{} · {}", agent.kind_label(), agent.branch),
    ];
    if let [Ok(id), Ok(title), Ok(body)] = args.map(CString::new) {
        unsafe { lekk_alert(id.as_ptr(), title.as_ptr(), body.as_ptr(), selected, sound) };
    }
}
pub(super) fn badge(agents: &[AgentRow]) {
    unsafe { lekk_badge(agents.iter().filter(|a| a.status == "waiting").count()) };
}
