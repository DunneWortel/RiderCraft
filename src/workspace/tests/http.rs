//! Requests in `.http` files.

use super::*;
use crate::http::serve;
use crate::workspace::http::{ExecuteHere, RunAllRequests};

fn answer(body: &str) -> String {
    format!("HTTP/1.1 200 OK\nContent-Type: application/json\n\n{body}")
}

#[gpui_kit::test]
fn requests_run_from_the_file_and_show_their_answers(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (place, asked) = serve(vec![answer("{\"token\":\"abc\"}"), answer("[1]"), answer("[2]")]);
    let other = "http://127.0.0.1:1";
    sample.write("http-client.env.json", &format!(r#"{{"dev": {{"host": "{place}"}}, "off": {{"host": "{other}"}}}}"#));
    sample.write(
        "App/calls.http",
        "### Login\n# @name login\nPOST {{host}}/login\n\nme\n\n### List\nGET {{host}}/list\nX-Token: {{login.response.body.$.token}}\n\n>> out.json\n",
    );
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/calls.http"), cx);
    this.read_with(cx, |this, _| assert_eq!(this.documents[0].page.runs(), [2, 7]));

    // Without an environment there is no host.
    cx.dispatch_action(ExecuteHere);
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        assert!(this.panel == Some(Panel::Http) && this.http.sending.is_none());
        assert!(this.http.history[0].answer.as_ref().unwrap_err().contains("host"));
        assert!(this.status.contains("host"), "{}", this.status);
    });

    this.update(cx, |this, _| this.http.environment = Some("dev".into()));
    cx.dispatch_action(RunAllRequests);
    cx.run_until_parked();
    this.read_with(cx, |this, cx| {
        assert_eq!(this.http.history.len(), 3);
        assert_eq!(this.http.text.read(cx).value().to_string(), "[\n  1\n]");
    });
    assert_eq!(sample.read("App/out.json"), "[1]");
    assert!(cx.debug_bounds("http-past-2").is_some());

    // The older answer is still there.
    let row = cx.debug_bounds("http-past-1").unwrap();
    cx.simulate_click(row.center(), Default::default());
    this.read_with(cx, |this, cx| assert!(this.http.text.read(cx).value().contains("\"token\": \"abc\"")));

    // The second one alone, which does not write over what is there.
    this.update_in(cx, |this, window, cx| this.run_requests(vec![7], window, cx));
    cx.run_until_parked();
    assert_eq!((sample.read("App/out.json"), sample.read("App/out-1.json")), ("[1]".into(), "[2]".into()));
    let asked = asked.join().unwrap();
    assert!(asked[0].starts_with("POST /login") && asked[0].ends_with("me"), "{}", asked[0]);
    assert!(asked[1].to_lowercase().contains("x-token: abc"), "{}", asked[1]);
}

#[gpui_kit::test]
fn marks_keep_with_their_requests(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/calls.http", "GET http://127.0.0.1:1/\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/calls.http"), cx);
    cx.simulate_input("###");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.documents[0].page.runs(), [1]));
    // Nothing listens there, which is told.
    cx.simulate_keystrokes("ctrl-enter");
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert!(this.http.history[0].answer.is_err()));
}

#[gpui_kit::test]
fn the_arrow_beside_a_request_sends_it(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/calls.http", "### One\nGET http://127.0.0.1:1/\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/calls.http"), cx);
    let place = this.read_with(cx, |this, cx| {
        let editor = this.documents[0].editor.read(cx);
        let code = editor.input_bounds().left() + editor.line_number_width();
        gpui_kit::point(code - gpui_kit::px(crate::workspace::page::ICON), editor.row_bounds(1).unwrap().center().y)
    });
    cx.simulate_click(place, Default::default());
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert!(this.http.history[0].answer.is_err()));
}
