use super::Tenant;
use reqwest::{
    Method,
    blocking::{Client, Response},
    header::{COOKIE, HOST, ORIGIN, SET_COOKIE},
    redirect, retry,
};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

#[cfg(unix)]
#[path = "transport.rs"]
pub(super) mod transport;

pub(super) struct Web {
    host: String,
    client: Client,
    port: u16,
    cookie: String,
}

impl Web {
    fn request(&self, method: Method, path: &str) -> reqwest::blocking::RequestBuilder {
        let host = self.host.as_str();
        self.client
            .request(method, format!("http://127.0.0.1:{}{path}", self.port))
            .header(HOST, host)
            .header(ORIGIN, format!("http://{host}"))
    }
    fn client() -> Client {
        Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap()
    }
    fn login(t: &Tenant, user: &str) -> Self {
        let client = Self::client();
        let link = t.success(&["login", "probe", user], None);
        let web = Self::exchange(t, client, "probe", &link, true);
        let html = web.page();
        assert!(html.contains("Release checklist") && html.contains(&format!("{user}@probe.test")));
        web
    }
    pub(super) fn exchange(
        t: &Tenant,
        client: Client,
        app: &str,
        link: &str,
        check_replay: bool,
    ) -> Self {
        let mut web = Self {
            client,
            host: format!("{app}.localhost:{}", t.web),
            port: t.web,
            cookie: String::new(),
        };
        if check_replay {
            assert_eq!(web.request(Method::GET, "/").send().unwrap().status(), 401);
        }
        let prefix = format!("http://{}/.goverun/login#", web.host);
        let code = link.lines().find_map(|s| s.strip_prefix(&prefix)).unwrap();
        let login = || {
            web.request(Method::POST, "/.goverun/login")
                .body(code.to_owned())
                .send()
                .unwrap()
        };
        let response = login();
        assert_eq!(response.status(), 204);
        if check_replay {
            assert_eq!(login().status(), 401);
        }
        let header = response.headers()[SET_COOKIE].to_str().unwrap();
        assert!(
            header.to_ascii_lowercase().contains("httponly")
                && header.to_ascii_lowercase().contains("samesite=strict")
        );
        web.cookie = header.split(';').next().unwrap().into();
        web
    }
    fn get(&self) -> Response {
        self.visit(Method::GET, "/")
    }
    pub(super) fn visit(&self, method: Method, path: &str) -> Response {
        self.request(method, path)
            .header(COOKIE, &self.cookie)
            .send()
            .unwrap()
    }
    pub(super) fn page(&self) -> String {
        let page = self.get();
        assert_eq!(page.status(), 200);
        page.text().unwrap()
    }
    pub(super) fn post(&self, body: Value) -> Response {
        self.submit("/tasks", body)
    }
    pub(super) fn submit(&self, path: &str, body: Value) -> Response {
        self.request(Method::POST, path)
            .header(COOKIE, &self.cookie)
            .json(&body)
            .send()
            .unwrap()
    }
}

#[cfg(unix)]
fn browser_check(t: &Tenant, chrome: &std::ffi::OsStr) {
    use super::browser::Browser;
    t.success(&["access", "probe", "editor", "alex"], None);
    let link = t.success(&["login", "probe", "alex"], None);
    let url = link
        .lines()
        .find(|line| line.starts_with(&format!("http://probe.localhost:{}/.goverun/login#", t.web)))
        .unwrap();
    let mut b = Browser::launch(chrome);
    b.call("Page.navigate", json!({"url":url}));
    b.wait("document.querySelector('h1')?.textContent === 'Release checklist' && document.querySelector('small')?.textContent === 'alex@probe.test'");
    b.wait("document.querySelector('p[role=status]').offsetHeight > 0");
    let add = |b: &mut Browser, title: &str| {
        b.run(&format!("{{let input=document.querySelector('input[type=text]'); input.value='{title}'; input.dispatchEvent(new Event('input')); document.querySelector('button').click()}}"));
    };
    add(&mut b, "Review UI");
    b.wait("document.querySelector('li span')?.textContent === 'Review UI' && document.querySelector('output').textContent === '1 open'");
    t.success(&["access", "probe", "viewer", "alex"], None);
    add(&mut b, "Forbidden in browser");
    b.wait("!document.querySelector('[role=alert]').hidden && document.querySelector('[role=alert]').textContent.includes('Permission denied')");
    t.success(&["access", "probe", "editor", "alex"], None);
    b.run("document.querySelector('input[type=checkbox]').click()");
    b.wait("document.querySelector('[aria-checked=true]')?.checked && document.querySelector('output').textContent === '0 open'");
    b.run("document.documentElement.dataset.beforeReload = '1'");
    b.call("Page.reload", json!({}));
    b.wait("!document.documentElement.dataset.beforeReload && document.querySelector('li span')?.textContent === 'Review UI' && document.querySelector('[aria-checked=true]')?.checked");
    t.success(&["access", "probe", "editor", "sasha"], None);
    let link = t.success(&["login", "probe", "sasha"], None);
    let url = link
        .lines()
        .find(|line| line.starts_with(&format!("http://probe.localhost:{}/.goverun/login#", t.web)))
        .unwrap();
    let mut second = Browser::launch(chrome);
    second.call("Page.navigate", json!({"url":url}));
    second.wait("document.querySelector('small')?.textContent === 'sasha@probe.test' && !document.querySelector('li')");
    add(&mut second, "Review export");
    second.wait("document.querySelector('li span')?.textContent === 'Review export' && document.querySelectorAll('li').length===1");
    b.run("document.documentElement.dataset.beforeReload = '1'");
    b.call("Page.reload", json!({}));
    b.wait("!document.documentElement.dataset.beforeReload && document.querySelector('li span')?.textContent === 'Review UI' && document.querySelectorAll('li').length===1");
    t.success(&["access", "probe", "none", "sasha"], None);
    second.call("Page.reload", json!({}));
    second.wait("performance.getEntriesByType('navigation')[0]?.responseStatus===403");
    assert!(
        t.success(&["audit", "probe", "--user", "sasha", "--denied"], None)
            .contains("Denied by Goverun")
    );
    t.success(&["access", "probe", "none", "alex"], None);
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn rust_task_list_enforces_isolation_and_live_role_changes() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    let out = t.success(&["init", "probe"], None);
    assert!(out.contains("Created ") && out.contains("dev@probe.test"));
    #[cfg(unix)]
    if let Some(chrome) = std::env::var_os("GOVERUN_TEST_CHROMIUM") {
        browser_check(&t, &chrome);
    }
    let dev = Web::login(&t, "dev");
    t.success(&["access", "probe", "editor"], None);
    assert_eq!(dev.post(json!({"title":"  "})).status(), 400);
    let response = dev.post(json!({"title":" Ship <release> "}));
    assert_eq!(response.status(), 200);
    let task: Value = response.json().unwrap();
    assert_eq!(task["title"], "Ship <release>");
    assert_eq!(task["done"], false);
    let page = dev.page();
    assert!(page.contains("Ship &lt;release&gt;") && page.contains("1 open"));
    t.success(&["access", "probe", "viewer"], None);
    let denied = dev.post(json!({"title":"Forbidden"}));
    assert_eq!(denied.status(), 403);
    assert!(denied.text().unwrap().contains("Permission denied"));
    t.success(&["access", "probe", "editor"], None);
    let changed = dev.post(json!({"id":task["id"],"done":true}));
    assert_eq!(changed.status(), 200);
    assert_eq!(changed.json::<Value>().unwrap()["done"], true);
    let page = dev.page();
    assert!(page.contains("aria-checked=\"true\" checked") && page.contains("0 open"));
    t.success(&["access", "probe", "editor", "sam"], None);
    let sam = Web::login(&t, "sam");
    assert!(!sam.page().contains("Ship &lt;release&gt;"));
    assert_eq!(sam.post(json!({"title":"Review copy"})).status(), 200);
    assert!(sam.page().contains("Review copy"));
    assert!(!dev.page().contains("Review copy"));
    t.success(&["access", "probe", "none", "sam"], None);
    assert_eq!(sam.get().status(), 403);
    let denied = t.success(&["audit", "probe", "--user", "sam", "--denied"], None);
    assert!(denied.contains("Denied by Goverun"));
    let changes = t.success(&["audit", "probe", "--changes", "--json"], None);
    let events: Vec<Value> = serde_json::from_str(&changes).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e["details"]["table"] == "tasks" && e["action"] == "UPDATE")
    );
    assert!(!changes.contains("Ship <release>"));
    let audit = t.success(&["audit", "probe", "--raw"], None);
    assert!(
        audit.contains("INSERT probe.tasks")
            && audit.contains("UPDATE probe.tasks")
            && !audit.contains("Forbidden")
    );
}
