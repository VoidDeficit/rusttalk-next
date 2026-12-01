use super::*;
use egui_kittest::{Harness, kittest::Queryable};

fn three_servers() -> Home {
    let (mut fixture, _sent) = files_harness(true);
    let mut home = fixture.state_mut().take().unwrap();
    home.view = View::Server(0);
    for (name, id) in [("Camp", 4), ("Lake", 5)] {
        let known = KnownServer {
            address: format!("https://{}.example.org/", name.to_lowercase())
                .parse()
                .unwrap(),
            server_id: [id; 32],
            tls_fingerprint: None,
        };
        let mut server = new_server(known, name, home.servers[0].commands.clone());
        server.dir = home.servers[0].dir.clone();
        server.dir.name = Some(name.into());
        home.servers.push(server);
    }
    home
}

fn rail(home: Home, dark: bool, size: Vec2) -> Harness<'static, Home> {
    let mut h = Harness::builder()
        .with_size(size)
        .with_context_setup(ui::install)
        .with_theme(if dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        })
        .build_ui_state(
            |ui, home| {
                let colors = ui::colors(ui);
                Panel::left("servers")
                    .resizable(false)
                    .exact_size(RAIL_WIDTH)
                    .frame(panel_frame(colors.rail))
                    .show(ui, |ui| server_rail(ui, home));
                CentralPanel::default()
                    .frame(panel_frame(colors.main))
                    .show(ui, |_| {});
            },
            home,
        );
    h.run_steps(3);
    h
}

/// The rail's server names from top to bottom.
fn shown(h: &Harness<'_, Home>, names: &[&str]) -> Vec<String> {
    let mut found: Vec<(f32, String)> = (names.iter())
        .map(|name| {
            let rect = h.get_by_role_and_label(Role::Button, name).rect();
            (rect.top(), name.to_string())
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.into_iter().map(|(_, name)| name).collect()
}

#[test]
fn dragging_a_server_in_the_rail_saves_its_place() {
    for dark in [true, false] {
        let home = three_servers();
        let first = home.servers[0].name().to_owned();
        let mut h = rail(home, dark, Vec2::new(1100., 700.));
        let names = [first.as_str(), "Camp", "Lake"];
        assert_eq!(shown(&h, &names), names);

        // Lake goes above the first server.
        let from = h
            .get_by_role_and_label(Role::Button, "Lake")
            .rect()
            .center();
        let to = h.get_by_role_and_label(Role::Button, &first).rect().top();
        let pointer = |pos, pressed: Option<bool>| match pressed {
            None => egui::Event::PointerMoved(pos),
            Some(pressed) => egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            },
        };
        h.event(pointer(from, None));
        h.event(pointer(from, Some(true)));
        h.run_steps(2);
        for step in 1..=6 {
            let y = from.y + (to + 4.0 - from.y) * step as f32 / 6.0;
            h.event(pointer(egui::pos2(from.x, y), None));
            h.run_steps(1);
        }
        save(&mut h, "dragging", dark);
        let end = egui::pos2(from.x, to + 4.0);
        h.event(pointer(end, Some(false)));
        h.run_steps(3);
        assert_eq!(shown(&h, &names), ["Lake", first.as_str(), "Camp"]);
        let home = h.state();
        let saved = home.voice.audio.snapshot().server_order.clone();
        let lake = home.servers[2].address.to_string();
        assert_eq!(saved.first(), Some(&lake));
        // Nothing else moved: the open server is still the one it was.
        assert!(home.view == View::Server(0));
        save(&mut h, "dropped", dark);
    }
}

fn save(h: &mut Harness<'_, Home>, name: &str, dark: bool) {
    if let Some(dir) = std::env::var_os("RUSTTALK_RAIL_ORDER_SCREENSHOTS") {
        let theme = if dark { "dark" } else { "light" };
        let path = PathBuf::from(dir).join(format!("rail-{name}-{theme}.png"));
        h.render().unwrap().save(path).unwrap();
    }
}

#[test]
fn a_server_moves_up_and_down_from_its_menu() {
    let mut home = three_servers();
    assert_eq!(home.rail_order(), [0, 1, 2]);
    assert_eq!(home.can_step(0), (false, true));
    home.step_server(2, true);
    assert_eq!(home.rail_order(), [0, 2, 1]);
    home.step_server(0, false);
    assert_eq!(home.rail_order(), [2, 0, 1]);
    assert_eq!(home.can_step(1), (true, false));
    home.step_server(1, false);
    assert_eq!(home.rail_order(), [2, 0, 1]);
}

#[test]
fn a_server_let_go_over_the_chat_stays_put() {
    let home = three_servers();
    let first = home.servers[0].name().to_owned();
    let mut h = rail(home, true, Vec2::new(1100., 700.));
    let from = h
        .get_by_role_and_label(Role::Button, "Lake")
        .rect()
        .center();
    let to = h.get_by_role_and_label(Role::Button, &first).rect().top();
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    h.event(egui::Event::PointerMoved(from));
    h.event(button(from, true));
    h.run_steps(2);
    // Up to the first server's height, but out over the chat.
    for step in 1..=6 {
        let t = step as f32 / 6.0;
        let at = egui::pos2(from.x + 500.0 * t, from.y + (to + 4.0 - from.y) * t);
        h.event(egui::Event::PointerMoved(at));
        h.run_steps(1);
    }
    h.event(button(egui::pos2(from.x + 500.0, to + 4.0), false));
    h.run_steps(3);
    let names = [first.as_str(), "Camp", "Lake"];
    assert_eq!(shown(&h, &names), names);
    assert!(h.state().voice.audio.snapshot().server_order.is_empty());
}
