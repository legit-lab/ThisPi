use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{ExtensionRunner, lock};
use crate::extensions::component::JsComponent;

const SPINNER: &str = "\x1b_pi:spinner\x07";
const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Default)]
struct Cached {
    width: Option<usize>,
    pending: bool,
    animating: bool,
    lines: Vec<String>,
    refresh: Option<Instant>,
}

pub(in crate::extensions) fn render_component(
    runner: &ExtensionRunner,
    method: &'static str,
    params: Value,
) -> JsComponent {
    let weak = runner.weak();
    let state = Arc::new(Mutex::new(Cached::default()));
    let started = Instant::now();
    JsComponent::native(move |width| {
        let Some(runner) = weak.upgrade().filter(|runner| !runner.is_stale()) else { return Vec::new() };
        let (fetch, animate, output) = {
            let mut state = lock(&state);
            let fetch = !state.pending
                && (state.width != Some(width) || state.refresh.is_some_and(|time| time <= Instant::now()));
            let animate = !state.animating && state.lines.iter().any(|line| line.contains(SPINNER));
            state.pending |= fetch;
            state.animating |= animate;
            let frame = FRAMES[(started.elapsed().as_millis() / 80 % FRAMES.len() as u128) as usize];
            let output = state
                .lines
                .iter()
                .map(|line| pi_tui::utils::truncate_to_width(&line.replace(SPINNER, frame), width))
                .collect();
            (fetch, animate, output)
        };
        if fetch {
            let mut request = params.clone();
            request["width"] = json!(width);
            let state = Arc::clone(&state);
            let weak = runner.weak();
            tokio::spawn(async move {
                let Some(runner) = weak.upgrade() else { return };
                let result = runner.call_json("renderNative", vec![json!(method), request]).await;
                let refresh = {
                    let mut state = lock(&state);
                    state.pending = false;
                    state.width = Some(width);
                    match result {
                        Ok(value) => {
                            state.lines = value["lines"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect();
                            state.refresh = value["refreshMs"]
                                .as_u64()
                                .and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms.max(250))));
                        }
                        Err(error) => {
                            eprintln!("Native extension {method}: {}", error.message);
                            state.lines.clear();
                            state.refresh = None;
                        }
                    }
                    state.refresh
                };
                runner.bindings().ui.request_render(false);
                drop(runner);
                if let Some(refresh) = refresh {
                    redraw_after(weak, Arc::downgrade(&state), refresh).await;
                }
            });
        }
        if animate {
            let state = Arc::downgrade(&state);
            let weak = runner.weak();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                if let (Some(runner), Some(state)) = (weak.upgrade(), state.upgrade()) {
                    lock(&state).animating = false;
                    runner.bindings().ui.request_render(false);
                }
            });
        }
        output
    })
}

async fn redraw_after(runner: Weak<ExtensionRunner>, state: Weak<Mutex<Cached>>, refresh: Instant) {
    tokio::time::sleep_until(refresh.into()).await;
    if let (Some(runner), Some(state)) = (runner.upgrade(), state.upgrade())
        && lock(&state).refresh == Some(refresh)
    {
        runner.bindings().ui.request_render(false);
    }
}
