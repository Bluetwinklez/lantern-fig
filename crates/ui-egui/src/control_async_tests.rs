// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Saves and renders the window runs on worker threads answer as the commands they stand for.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::sync::mpsc::channel;

use base64::Engine as _;
use lantern_fig_engine::Session;
use lantern_fig_engine::file_access::Roots;
use serde_json::{Value, json};

use crate::control::ControlRequest;
use crate::{FigApp, NoServices};

/// `ui.render` with `params`, as the control channel runs it: the size of the PNG it answers.
fn render(app: &mut FigApp, params: Value) -> (u32, u32) {
    let (reply, rx) = channel();
    let r = ControlRequest { roots: None, id: json!(1), method: "ui.render".into(), params, reply, state: Default::default() };
    assert!(crate::control_async::try_dispatch(app, &egui::Context::default(), r).is_none(), "rendered on a worker");
    let data = rx.recv().unwrap().result.unwrap()["data"].as_str().unwrap().to_string();
    let png = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    image::load_from_memory(&png).unwrap().to_rgba8().dimensions()
}

#[test]
fn a_render_without_ids_draws_the_selection_as_file_export_does() {
    let mut s = Session::new();
    s.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 200, "height": 100})).unwrap();
    let small = s.execute("shape.rectangle", &json!({"x": 300, "y": 0, "width": 20, "height": 10})).unwrap()["id"].clone();
    let mut app = FigApp::new(s, Box::new(NoServices));
    app.session.execute("select.set", &json!({"ids": []})).unwrap();
    let page = render(&mut app, json!({}));
    app.session.execute("select.set", &json!({"ids": [small]})).unwrap();
    let selection = render(&mut app, json!({}));
    assert_eq!(selection, render(&mut app, json!({"ids": [small]})), "the selection, as if its ids were given");
    assert!(selection.0 < page.0, "not the whole page");
}

#[test]
fn save_chosen_again_while_writing_saves_the_tab_it_was_chosen_in() {
    let dir = std::env::temp_dir().join(format!("lantern-fig-save-again-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (dir.join("a.figcraft"), dir.join("b.figcraft"));
    let mut s = Session::new();
    s.execute("file.saveAs", &json!({"path": a.to_string_lossy()})).unwrap();
    s.execute("file.new", &json!({})).unwrap();
    s.execute("file.saveAs", &json!({"path": b.to_string_lossy()})).unwrap();
    s.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
    let b_bytes = std::fs::read(&b).unwrap();
    let mut app = FigApp::new(s, Box::new(NoServices));
    app.session.active = 0;
    app.session.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
    app.save_in_background();
    // Edited and saved again in A while A's file is written, then B comes to the front.
    app.session.execute("shape.rectangle", &json!({"x": 50, "width": 10, "height": 10})).unwrap();
    app.save_in_background();
    app.session.active = 1;
    crate::control_async::finish_saves(&mut app);
    assert!(!app.session.docs[0].is_dirty(), "A's second save wrote its later edit");
    assert!(app.session.docs[1].is_dirty(), "B was never saved");
    assert_eq!(std::fs::read(&b).unwrap(), b_bytes, "B's file is untouched");
    assert_eq!(app.session.active, 1, "B stays in front");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_chosen_again_by_a_confined_request_keeps_its_roots() {
    let dir = std::env::temp_dir().join(format!("lantern-fig-save-again-roots-{}", std::process::id()));
    let (inside, outside) = (dir.join("inside"), dir.join("outside"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let file = outside.join("doc.figcraft");
    let mut s = Session::new();
    s.execute("file.saveAs", &json!({"path": file.to_string_lossy()})).unwrap();
    let mut app = FigApp::new(s, Box::new(NoServices));
    app.session.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
    app.save_in_background();
    // Edited, then Save chosen by a request confined to `inside` while the first save is written.
    app.session.execute("shape.rectangle", &json!({"x": 50, "width": 10, "height": 10})).unwrap();
    let inside_path = inside.display().to_string();
    let roots = Arc::new(Roots::new(std::slice::from_ref(&inside_path), std::slice::from_ref(&inside_path)).unwrap());
    lantern_fig_engine::file_access::confined(Some(&roots), || app.save_in_background());
    crate::control_async::finish_saves(&mut app);
    assert!(app.session.ds().unwrap().is_dirty(), "the confined Save didn't write outside its roots");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `engine.execute {command, params}`, as the control channel runs it: whether a worker took it
/// (the request is not handed back) and what it answered.
fn execute_on_worker(app: &mut FigApp, command: &str, params: Value) -> (bool, Result<Value, String>) {
    let (reply, rx) = channel();
    let r = ControlRequest {
        roots: None,
        id: json!(1),
        method: "engine.execute".into(),
        params: json!({"command": command, "params": params}),
        reply,
        state: Default::default(),
    };
    let taken = crate::control_async::try_dispatch(app, &egui::Context::default(), r).is_none();
    let answer = if taken { rx.recv().unwrap().result } else { Err("not taken".into()) };
    (taken, answer)
}

#[test]
fn file_export_and_export_layers_from_the_control_channel_run_on_a_worker() {
    let mut s = Session::new();
    s.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 40, "height": 20})).unwrap();
    let mut app = FigApp::new(s, Box::new(NoServices));
    let params = json!({"format": "png"});
    let (taken, answer) = execute_on_worker(&mut app, "file.export", params.clone());
    assert!(taken, "file.export was handed to a worker");
    assert_eq!(answer.unwrap(), app.session.execute("file.export", &params).unwrap(), "the same answer as running it in place");
    let (taken, answer) = execute_on_worker(&mut app, "file.export", json!({"format": "png", "bogus": 1}));
    assert!(taken && answer.is_err(), "a refused request is still answered, by the checks the command makes");
    let (taken, answer) = execute_on_worker(&mut app, "file.exportLayers", json!({}));
    assert!(taken, "file.exportLayers was handed to a worker");
    assert!(answer.is_err(), "no layer has export settings: {answer:?}");
    let (taken, _) = execute_on_worker(&mut app, "node.get", json!({}));
    assert!(!taken, "other commands are not handed over");
}

#[test]
fn an_export_stops_when_cancelled_or_when_its_client_gave_up() {
    use lantern_fig_engine::EngineError;
    use lantern_fig_engine::cmd::file::{EXPORT_CANCELLED, PreparedExport};
    use std::sync::atomic::Ordering;

    let mut s = Session::new();
    s.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 40, "height": 20})).unwrap();
    let job = PreparedExport::prepare(&s, &json!({"format": "png"})).unwrap();
    job.cancel_flag().store(true, Ordering::Release);
    match job.run() {
        Err(EngineError::Other(why)) => assert_eq!(why, EXPORT_CANCELLED),
        other => panic!("a cancelled export reports it: {other:?}"),
    }

    // The transport gave up on the request (its client timed out): nothing is rendered or written.
    let dir = std::env::temp_dir().join(format!("lantern-fig-export-abandoned-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("late.png");
    let mut app = FigApp::new(s, Box::new(NoServices));
    let (reply, rx) = channel();
    let state = crate::control::RequestGate::new();
    state.abandon();
    let r = ControlRequest {
        roots: None,
        id: json!(1),
        method: "engine.execute".into(),
        params: json!({"command": "file.export", "params": {"format": "png", "path": file.to_string_lossy()}}),
        reply,
        state,
    };
    assert!(crate::control_async::try_dispatch(&mut app, &egui::Context::default(), r).is_none());
    let answer = rx.recv().unwrap().result;
    assert_eq!(answer, Err(EXPORT_CANCELLED.to_string()));
    assert!(!file.exists(), "nothing was written");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_save_as_with_a_path_waits_for_the_save_in_flight_like_a_save() {
    let req = |command: &str, params: Value| {
        let (reply, _rx) = channel();
        ControlRequest { roots: None, id: json!(1), method: "engine.execute".into(), params: json!({"command": command, "params": params}), reply, state: Default::default() }
    };
    let mut app = FigApp::new(Session::new(), Box::new(NoServices));
    let save_as = req("file.saveAs", json!({"path": "x.lfig"}));
    assert!(!crate::control_async::waits_for_save(&app, &save_as), "nothing is being written");
    app.async_control.in_flight = 1;
    assert!(crate::control_async::waits_for_save(&app, &save_as));
    assert!(crate::control_async::waits_for_save(&app, &req("file.save", json!({}))));
    assert!(!crate::control_async::waits_for_save(&app, &req("file.saveAs", json!({}))), "no path: a dialog, not a write");
    assert!(!crate::control_async::waits_for_save(&app, &req("shape.rectangle", json!({}))));
}

/// Queue `calls` as `engine.execute` requests at once and draw one frame, which only starts the
/// first one's worker; then draw until every one is answered.
fn through_the_queue(u: &mut crate::layers_drag_tests::Ui, calls: Vec<(&str, Value)>, meanwhile: impl FnOnce(&mut FigApp)) -> Vec<Result<Value, String>> {
    let mut answers = Vec::new();
    for (i, (command, params)) in calls.into_iter().enumerate() {
        let (reply, rx) = channel();
        let params = json!({"command": command, "params": params});
        u.app.control_queue.push(ControlRequest { roots: None, id: json!(i), method: "engine.execute".into(), params, reply, state: Default::default() });
        answers.push(rx);
    }
    u.frame(vec![]);
    assert!(crate::control_async::reading(&u.app), "the first request's work is on a worker");
    meanwhile(&mut u.app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut done = Vec::new();
    for rx in answers {
        loop {
            if let Ok(reply) = rx.try_recv() {
                done.push(reply.result);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "answered");
            std::thread::sleep(std::time::Duration::from_millis(2));
            u.frame(vec![]);
        }
    }
    done
}

fn png() -> String {
    let mut out = std::io::Cursor::new(Vec::new());
    let img = image::RgbaImage::from_fn(16, 16, |x, _| if x < 8 { image::Rgba([200, 30, 30, 255]) } else { image::Rgba([30, 30, 200, 255]) });
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    base64::engine::general_purpose::STANDARD.encode(out.into_inner())
}

#[test]
fn a_file_opened_over_the_control_channel_is_read_on_a_worker_and_later_requests_act_on_it() {
    let dir = std::env::temp_dir().join(format!("lantern-fig-control-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.lfig").to_string_lossy().into_owned();
    let mut saved = Session::new();
    saved.execute("shape.ellipse", &json!({"x": 0, "y": 0, "width": 10, "height": 10})).unwrap();
    saved.execute("file.saveAs", &json!({"path": path})).unwrap();
    let mut u = crate::layers_drag_tests::Ui::new(Session::new());
    let rect = json!({"x": 0, "y": 0, "width": 5, "height": 5});
    let answers = through_the_queue(&mut u, vec![("file.open", json!({"path": path})), ("shape.rectangle", rect)], |app| {
        assert_eq!(app.session.docs.len(), 1, "nothing opened before it is read");
    });
    assert_eq!(answers[0].as_ref().unwrap()["index"], 1);
    assert!(answers[1].is_ok());
    let s = &u.app.session;
    assert_eq!((s.docs.len(), s.active, s.ds().unwrap().path.as_deref()), (2, 1, Some(path.as_str())));
    assert_eq!(s.doc().unwrap().nodes().filter(|n| !n.is_page()).count(), 2, "the rectangle waited for the file");
    let answers = through_the_queue(&mut u, vec![("file.open", json!({"path": dir.join("missing.lfig").to_string_lossy()}))], |_| {});
    assert!(answers[0].is_err() && u.app.session.docs.len() == 2, "the command says what is wrong: {answers:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_import_lands_in_the_file_it_was_asked_for_even_when_that_changed_meanwhile() {
    let mut u = crate::layers_drag_tests::Ui::new(Session::new());
    let first = u.app.session.ds().unwrap().uid;
    let import = json!({"data": png(), "name": "photo.png", "x": 0, "y": 0});
    let photos = |app: &FigApp, uid: u64| app.session.docs.iter().find(|d| d.uid == uid).unwrap().doc.nodes().filter(|n| n.name == "photo").count();
    let answers = through_the_queue(&mut u, vec![("file.import", import.clone())], |_| {});
    assert!(answers[0].is_ok(), "{answers:?}");
    assert_eq!(photos(&u.app, first), 1);
    let answers = through_the_queue(&mut u, vec![("file.import", import)], |app| {
        app.session.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 5, "height": 5})).unwrap();
        app.session.execute("file.new", &json!({"name": "Other"})).unwrap();
    });
    assert!(answers[0].is_ok(), "{answers:?}");
    let front = u.app.session.ds().unwrap().uid;
    assert_eq!((photos(&u.app, first), photos(&u.app, front)), (2, 0));
    assert_ne!(first, front, "the tab in front stays there");
}

#[test]
fn tracing_an_image_on_a_worker_gives_what_the_command_gives() {
    let place = |s: &mut Session| s.execute("file.import", &json!({"data": png(), "name": "photo.png", "x": 0, "y": 0})).unwrap()["id"].clone();
    let mut s = Session::new();
    let id = place(&mut s);
    s.execute("image.vectorize", &json!({"ids": [id]})).unwrap();
    let names = |s: &Session| s.doc().unwrap().nodes().map(|n| (n.name.clone(), n.width, n.height)).collect::<Vec<_>>();
    let mut u = crate::layers_drag_tests::Ui::new(Session::new());
    let id = place(&mut u.app.session);
    let answers = through_the_queue(&mut u, vec![("image.vectorize", json!({"ids": [id]}))], |_| {});
    assert!(answers[0].is_ok(), "{answers:?}");
    assert_eq!(names(&u.app.session), names(&s));
    assert!(u.app.session.undo().is_ok(), "one undo step");
}
