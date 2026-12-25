//! Run HTTP assertions from Rust, browser-only APIs inside a private Chromium
//! instance. Both sessions belong to the same disposable fixture user.
use super::{Tenant, Web};
use crate::browser::Browser;
use reqwest::{
    Method,
    header::{CACHE_CONTROL, COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE},
};
use serde_json::{Value, json};
use std::ffi::OsStr;

fn echo(web: &Web, t: &Tenant) {
    let root = format!("http://127.0.0.1:{}", t.web);
    let tasks = format!("tasks.localhost:{}", t.web);
    let get = |host: &str| {
        web.client
            .get(format!("{root}/"))
            .header(HOST, host)
            .header(COOKIE, &web.cookie)
    };
    assert_eq!(get(&tasks).send().unwrap().status(), 401);
    assert_eq!(
        web.client
            .get(format!("{root}/"))
            .header(HOST, "invalid")
            .send()
            .unwrap()
            .status(),
        421
    );
    let req = web
        .request(Method::GET, "/?value=hello%20world")
        .header(COOKIE, format!("{}; theme=dark", web.cookie))
        .header("X-Goverun-Email", "untrusted")
        .header("Authorization", "Bearer ignored")
        .header("X-Forwarded-Host", "invalid")
        .header("X-Rootcx-Ticket", "ignored");
    let response = req.send().unwrap();
    assert_eq!(response.status(), 200);
    let headers = response.headers();
    let trace = headers["x-goverun-trace"].to_str().unwrap().to_owned();
    assert_eq!(headers.get_all(SET_COOKIE).iter().count(), 1);
    assert!(headers[SET_COOKIE] == "theme=light; Path=/");
    assert_eq!(headers[CACHE_CONTROL], "private, no-store");
    let echo: Value = response.json().unwrap();
    assert!(
        echo == json!({"user":"dev@probe.test","host":web.host,"cookies":["theme"],
        "authorization":false,"query":"hello world","trace":trace})
    );
    let post = || {
        web.client
            .post(format!("{root}/file"))
            .header(HOST, &web.host)
            .header(COOKIE, &web.cookie)
    };
    assert_eq!(
        post()
            .header(ORIGIN, format!("http://{tasks}"))
            .send()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(post().send().unwrap().status(), 403);
    assert_eq!(
        web.visit(Method::GET, "/redirect").headers()[LOCATION],
        "/?value=ok"
    );
}

pub(crate) fn check(t: &Tenant, chrome: &OsStr) {
    t.success(&["access", "probe", "editor"], None);
    let web = Web::exchange(
        t,
        Web::client(),
        "probe",
        &t.success(&["login", "probe"], None),
        true,
    );
    echo(&web, t);
    let mut b = Browser::launch(chrome);
    let link = t.success(&["login", "probe"], None);
    let url = link
        .lines()
        .find(|line| line.starts_with(&format!("http://{}/.goverun/login#", web.host)))
        .unwrap();
    b.call("Page.navigate", json!({"url":url}));
    b.wait("location.hostname==='probe.localhost' && location.pathname==='/' && document.body?.innerText.includes('dev@probe.test')");
    // Binary content, multipart files, streams and WebSockets must all work
    // through the browser's network stack and the real Goverun proxy.
    b.run(r#"(async () => {
        const bytes=Uint8Array.from({length:1024*1024+57},(_,i)=>i%251)
        const form=new FormData()
        form.set('file',new Blob([bytes]),'binary.bin')
        for (const body of [bytes,form]) {
            const response=await fetch('/file',{method:'POST',body})
            const got=new Uint8Array(await response.arrayBuffer())
            if (!response.ok || got.length!==bytes.length || got.some((v,i)=>v!==bytes[i])) throw Error('upload')
        }
        const start=performance.now()
        const reader=(await fetch('/stream')).body.getReader()
        const first=await reader.read()
        if (!new TextDecoder().decode(first.value).includes('data: 0') || performance.now()-start>=3000) throw Error('stream')
        window.stopped=(async () => {
            try { while (!(await reader.read()).done) {} } catch {}
        })()
        const ws=new WebSocket('ws://'+location.host+'/ws')
        window.closedSocket=new Promise(resolve=>ws.onclose=()=>resolve())
        const reply=await new Promise((resolve,reject)=>{
            ws.onopen=()=>ws.send('hello')
            ws.onmessage=e=>resolve(e.data)
            ws.onerror=()=>reject(Error('socket'))
            setTimeout(()=>reject(Error('timeout')),5000)
        })
        if (reply!=='hello') throw Error('echo')
    })()"#);
    t.success(&["access", "probe", "none"], None);
    b.run(
        r#"Promise.race([
        Promise.all([window.closedSocket,window.stopped]),
        new Promise((_,reject)=>setTimeout(()=>reject(Error('still open')),5000))
    ])"#,
    );
    assert_eq!(web.visit(Method::GET, "/").status(), 403);
    t.success(&["access", "probe", "editor"], None);
    assert_eq!(web.visit(Method::POST, "/.goverun/logout").status(), 204);
    assert_eq!(web.visit(Method::GET, "/").status(), 401);
}
