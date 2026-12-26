//! Shows the window of another laptop's program, running here, on that laptop.

use std::sync::Arc;

use mesh_guest::remote::Link;

use crate::stream_relay::{CaptureSpec, InputEvent, StreamRelay};

/// Send pictures of the program's window and play back mouse and keyboard,
/// until dropped.
pub async fn show(pid: u32, link: Link) {
    let relay = Relay(Arc::new(StreamRelay::new()));
    // On this laptop's real screen, with real input: editors need both.
    relay.0.set_target_game(Some(pid), None, false, None);
    relay.0.set_direct(true);
    let pictures = async {
        let mut viewer = relay.0.subscribe_viewer(Some(CaptureSpec::clamped(1600, 900, 30, 72)));
        while viewer.video_rx.changed().await.is_ok() {
            // Whatever came while the last one was sent is skipped, so a slow
            // link shows fewer pictures instead of old ones.
            let Some(frame) = viewer.video_rx.borrow_and_update().clone() else {
                continue;
            };
            let _ = link.post("picture").body(frame.jpeg.clone()).send().await;
        }
    };
    let input = async {
        loop {
            let events = async {
                link.get("input").send().await?.error_for_status()?.json::<Vec<serde_json::Value>>().await
            };
            match events.await {
                Ok(events) => {
                    let events: Vec<InputEvent> =
                        events.into_iter().filter_map(|e| serde_json::from_value(e).ok()).collect();
                    if !events.is_empty() {
                        relay.0.apply_events(&events);
                    }
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
            }
        }
    };
    tokio::join!(pictures, input);
}

/// Releases held keys and stops capturing however the task ends.
struct Relay(Arc<StreamRelay>);

impl Drop for Relay {
    fn drop(&mut self) {
        self.0.stop_all();
    }
}
