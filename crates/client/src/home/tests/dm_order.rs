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

    home.notify.arrived(&server, [31; 32], 200, false);
    home.notify.arrived(&server, [32; 32], 100, false);
    assert_eq!(shown(&home), [BEN, CAT, ANN]);

    // A message of mine to Ann moves her up too.
    home.threads.entry(ANN).or_default().chat.messages = vec![note(ME, 300)];
    assert_eq!(shown(&home), [ANN, BEN, CAT]);

    // A new message from Cat puts her on top.
    home.notify.arrived(&server, [32; 32], 400, false);
    assert_eq!(shown(&home), [CAT, ANN, BEN]);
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
