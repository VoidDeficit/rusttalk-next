use super::*;

const BEN: Id = [21; 32];
const CAT: Id = [22; 32];

fn note(person: Id, at: i64) -> Msg {
    Msg {
        id: [at as u8; 32],
        person,
        at,
        body: Body::Text("hi".into()),
        backfilled: false,
        reply_to: None,
        quoted_author: None,
        edit_of: None,
        files: vec![],
        live: None,
        sticker: None,
        replicas: vec![],
        copy_files: vec![],
    }
}

#[test]
fn the_dm_with_the_newest_message_comes_first() {
    let (mut fixture, _sent) = files_harness(true);
    let mut home = fixture.state_mut().take().unwrap();
    for (index, peer) in [ANN, BEN, CAT].into_iter().enumerate() {
        home.servers[0].dir.dms.push(crate::server::Dm {
            channel: [30 + index as u8; 32],
            peer,
        });
        home.friends.accept(peer, "friend", 0);
    }
    let server = home.servers[0].address.clone();
    let shown = |home: &Home| home.dm_split().0;
    // Nothing yet: the order they were opened in.
    assert_eq!(shown(&home), [ANN, BEN, CAT]);

    home.notify.touched(&server, [31; 32], 200);
    home.notify.touched(&server, [32; 32], 100);
    assert_eq!(shown(&home), [BEN, CAT, ANN]);

    // A message of mine to Ann moves her up too.
    home.threads.entry(ANN).or_default().chat.messages = vec![note(ME, 300)];
    assert_eq!(shown(&home), [ANN, BEN, CAT]);

    // A new message from Cat puts her on top.
    home.notify.touched(&server, [32; 32], 400);
    assert_eq!(shown(&home), [CAT, ANN, BEN]);
}

/// Records not shown in the chat never move a DM: not loaded, not live.
#[test]
fn hidden_records_dont_move_a_dm() {
    let (mut fixture, _sent) = files_harness(true);
    let mut home = fixture.state_mut().take().unwrap();
    for (index, peer) in [ANN, BEN].into_iter().enumerate() {
        home.servers[0].dir.dms.push(crate::server::Dm {
            channel: [30 + index as u8; 32],
            peer,
        });
        home.friends.accept(peer, "friend", 0);
    }
    let server = home.servers[0].address.clone();
    home.notify.touched(&server, [31; 32], 100);
    home.threads.entry(ANN).or_default().chat.messages = vec![note(ANN, 50)];
    assert_eq!(home.dm_split().0, [BEN, ANN]);

    let hidden = [
        Body::Poke(String::new()),
        Body::VoiceRequest(rusttalk_core::messages::VoiceRequest::Ask([9; 32], 0)),
        Body::Unreadable,
    ];
    let mut later: Vec<Msg> = (hidden.into_iter().enumerate())
        .map(|(n, body)| Msg {
            body,
            ..note(ANN, 200 + n as i64)
        })
        .collect();
    later.push(Msg {
        edit_of: Some([50; 32]),
        ..note(ANN, 210)
    });
    let messages = &mut home.threads.get_mut(&ANN).unwrap().chat.messages;
    messages.extend(later);
    assert_eq!(home.dm_split().0, [BEN, ANN]);

    // A poke I send, live.
    let ctx = egui::Context::default();
    let poke = Msg {
        body: Body::Poke("hey".into()),
        ..note(ME, 300)
    };
    home.apply(&ctx, Update::Arrived(server.clone(), [30; 32], poke), 0.0);
    assert_eq!(home.dm_split().0, [BEN, ANN]);
    // A text does move it.
    home.apply(&ctx, Update::Arrived(server, [30; 32], note(ME, 301)), 0.0);
    assert_eq!(home.dm_split().0, [ANN, BEN]);
}

/// egui clicks a row on the frame the button is let go, so the order holds then too.
#[test]
fn the_order_holds_through_the_frame_a_click_lands() {
    let mut h = egui_kittest::Harness::builder().build_ui_state(
        |ui, (peers, shown): &mut (Vec<Id>, Vec<Id>)| {
            let mut order = peers.clone();
            hold_order(ui, "test order", &mut order);
            *shown = order;
        },
        (vec![ANN, BEN], Vec::new()),
    );
    h.run_steps(2);
    let at = egui::pos2(5.0, 5.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    // Kittest runs a frame per event.
    h.event(egui::Event::PointerMoved(at));
    h.step();
    h.event(button(true));
    // A message from Ben comes in while the button is down.
    h.state_mut().0 = vec![BEN, ANN];
    h.step();
    assert_eq!(h.state().1, [ANN, BEN]);
    h.event(button(false));
    h.step();
    assert_eq!(h.state().1, [ANN, BEN]);
    h.step();
    assert_eq!(h.state().1, [BEN, ANN]);
}

#[test]
fn a_held_click_keeps_the_order_it_started_with() {
    let mut peers = [CAT, ANN, BEN, ME];
    keep_order(&[ANN, BEN, CAT], &mut peers);
    assert_eq!(peers, [ANN, BEN, CAT, ME]);
}

#[test]
fn my_newest_message_at_startup_ranks_the_dm() {
    let (mut fixture, _sent) = files_harness(true);
    let mut home = fixture.state_mut().take().unwrap();
    for (index, peer) in [ANN, BEN].into_iter().enumerate() {
        home.servers[0].dir.dms.push(crate::server::Dm {
            channel: [30 + index as u8; 32],
            peer,
        });
        home.friends.accept(peer, "friend", 0);
    }
    let server = home.servers[0].address.clone();
    let ctx = egui::Context::default();
    // Ben wrote at 100; my unanswered message to Ann at 200 was the newest in hers.
    let found = vec![([31; 32], 100, false), ([30; 32], 200, true)];
    home.apply(&ctx, Update::Latest(server.clone(), found), 0.0);
    assert_eq!(home.dm_split().0, [ANN, BEN]);
    // Mine never counts as unread.
    assert_eq!(home.notify.activity[&(server, [30; 32])].latest, 0);
}
