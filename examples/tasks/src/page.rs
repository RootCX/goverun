use super::Task;
use std::fmt::Write;

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn render(app: &str, email: &str, tasks: &[Task]) -> String {
    let mut items = String::new();
    for task in tasks {
        write!(items, r#"<li><label><input type="checkbox" value="{}" aria-checked="{}"{}><span>{}</span></label></li>"#,
            escape(&task.id),task.done,if task.done {" checked"} else {""},escape(&task.title)).unwrap();
    }
    format!(
        include_str!("index.html"),
        style = include_str!("style.css"),
        app = escape(app),
        email = escape(email),
        open = tasks.iter().filter(|t| !t.done).count(),
        items = items,
        script = include_str!("browser.js")
    )
}

#[test]
fn server_rendering_escapes_text_and_counts_incomplete_tasks() {
    let task = |done| Task {
        id: "abcdef".into(),
        title: "<a> & \"quoted\"".into(),
        done,
    };
    let html = render("app", "</strong>", &[task(true), task(false)]);
    assert!(
        html.contains("&lt;/strong&gt;") && html.contains("&lt;a&gt; &amp; &quot;quoted&quot;")
    );
    assert!(html.contains("1 open") && html.contains("aria-checked=\"true\" checked"));
}
