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
