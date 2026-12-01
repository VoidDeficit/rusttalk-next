//! A friend request that waits on a server for the DM's key (#753) doesn't say
//! "Request sent" in Friends until it went.

use super::*;
use crate::{friends::Act, net::Update};
use egui_kittest::{Harness, kittest::Queryable};

type Screen = (Home, crate::update::Updater, crate::keystore::Keystore);

/// The whole screen on Friends → Pending, with a request to Ann.
fn screen(size: Vec2, dark: bool) -> Harness<'static, Option<Screen>> {
    let (mut files, _sent) = files_harness(dark);
    let mut home = files.state_mut().take().unwrap();
    home.view = View::Direct(None);
    home.layout.list = false;
    home.friends_tab = friends::Tab::Pending;
    home.friends.act(ANN, Act::Add, "Ann", 1);
    let data = tempfile::tempdir().unwrap();
    let mut harness = Harness::builder()
        .with_size(size)
        .with_context_setup(ui::install)
        .with_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        })
        .build_ui_state(
            |ui, screen: &mut Option<Screen>| {
                if let Some((home, updates, keystore)) = screen {
                    show(ui, home, updates, keystore);
                }
            },
            None,
        );
    *harness.state_mut() = Some((
        home,
        crate::update::Updater::new(data.path()),
        crate::keystore::without_keychain(data.path()),
    ));
    harness.run_steps(6);
    harness
}

fn shows(h: &Harness<'_, Option<Screen>>, label: &str) -> bool {
    h.query_all_by_label(label).next().is_some()
}

fn apply(h: &mut Harness<'_, Option<Screen>>, waiting: bool) {
    let ctx = h.ctx.clone();
    let home = &mut h.state_mut().as_mut().unwrap().0;
    let address = home.servers[0].address.clone();
    home.apply(&ctx, Update::FriendWaiting(address, ANN, waiting), 1.);
    h.run_steps(3);
}

fn screenshot(h: &mut Harness<'_, Option<Screen>>, name: &str, size: Vec2, dark: bool) {
    if let Ok(dir) = std::env::var("RUSTTALK_TEST_SCREENSHOTS") {
        std::fs::create_dir_all(&dir).unwrap();
        let theme = if dark { "dark" } else { "light" };
        let path = format!("{dir}/{name}-{theme}-{}x{}.png", size.x, size.y);
        h.render().unwrap().save(path).unwrap();
    }
}

#[test]
fn a_request_waiting_for_the_dm_key_does_not_say_sent() {
    for dark in [true, false] {
        for size in [Vec2::new(390., 844.), Vec2::new(1100., 700.)] {
            let mut h = screen(size, dark);
            assert!(shows(&h, t!("friends.sent")));
            apply(&mut h, true);
            assert!(shows(&h, t!("friends.waiting")));
            assert!(!shows(&h, t!("friends.sent")));
            screenshot(&mut h, "friend-waiting", size, dark);
            // It went: sent again.
            apply(&mut h, false);
            assert!(shows(&h, t!("friends.sent")));
            assert!(!shows(&h, t!("friends.waiting")));
        }
    }
}

#[test]
fn leaving_the_server_forgets_its_waiting_requests() {
    let mut h = screen(Vec2::new(1100., 700.), true);
    apply(&mut h, true);
    let home = &mut h.state_mut().as_mut().unwrap().0;
    home.remove_server(0);
    assert!(!home.friend_waiting(&ANN));
}
