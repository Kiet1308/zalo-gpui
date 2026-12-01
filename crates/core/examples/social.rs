//! Read-only check of friend requests and group roles, and a voice message to one's own "Cloud của tôi".
//! Prints counts and outcomes, never names. `cargo run --example social -- <data dir> [recording.m4a]` with the app closed.
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use zalo_core::{Body, Cmd, Engine, Event, Kind, Thread, engine::Net};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let engine = Engine::start(PathBuf::from(&args[1]), false, false).expect("close the app first");
    let (mut cloud, mut groups, mut online) = (0, vec![], false);
    let start = Instant::now();
    let wait = |limit: u64, f: &mut dyn FnMut(Event) -> bool| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(limit) {
            match engine.events.try_recv() {
                Ok(e) => {
                    if f(e) {
                        return true;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        false
    };
    wait(40, &mut |e| {
        match e {
            Event::Net(Net::Online) => online = true,
            Event::Contacts { friends, groups: g } => {
                cloud = friends.iter().find(|c| c.name == "Cloud của tôi").map_or(0, |c| c.id);
                groups = g.iter().map(|g| (g.extra, g.id)).collect();
            }
            _ => {}
        }
        online && cloud != 0
    });
    println!("online {online} after {} ms, {} groups", start.elapsed().as_millis(), groups.len());
    engine.send(Cmd::Requests);
    let t = Instant::now();
    let mut seen = None;
    wait(15, &mut |e| {
        match e {
            Event::Requests(l) => {
                seen = Some((
                    l.iter().filter(|r| !r.sent).count(),
                    l.iter().filter(|r| r.sent).count(),
                    l.iter().all(|r| !r.who.name.is_empty()),
                ))
            }
            Event::Notice(n) => println!("notice: {n}"),
            _ => {}
        }
        seen.is_some()
    });
    println!("requests (received, sent, all named): {seen:?} in {} ms", t.elapsed().as_millis());
    groups.sort();
    for (size, id) in groups.iter().filter(|g| g.0 >= 3).take(3) {
        engine.send(Cmd::Members(*id));
        let t = Instant::now();
        let mut got = None;
        wait(15, &mut |e| {
            if let Event::Members { group, list, owner, deputies } = e
                && group == *id
            {
                got = Some((list.len(), owner != 0, list.iter().any(|c| c.id == owner), deputies.len()));
            }
            got.is_some()
        });
        println!(
            "group of {size}: (members, owner known, owner among them, deputies) {got:?} in {} ms",
            t.elapsed().as_millis()
        );
    }
    if let Some(path) = args.get(2) {
        let t = Thread { kind: Kind::User, id: cloud };
        std::thread::sleep(Duration::from_secs(1));
        while engine.events.try_recv().is_ok() {}
        let start = Instant::now();
        engine.send(Cmd::SendVoice(t, PathBuf::from(path), 2000));
        let (mut id, mut body) = (None, None);
        wait(40, &mut |e| {
            match e {
                Event::Sent { thread, id: i, .. } if thread == t => id = Some(i),
                Event::Updated { thread, msg } if thread == t => body = Some((msg.msg_type, msg.body)),
                Event::Message { thread, msg, .. } if thread == t && msg.id != 0 => {
                    body = Some((msg.msg_type, msg.body))
                }
                Event::Notice(n) => println!("notice: {n}"),
                _ => {}
            }
            id.is_some() && body.is_some()
        });
        let what = body.map(|(kind, b)| match b {
            Body::Voice { url, ms } => format!("{kind} Voice {ms} ms, https {}", url.starts_with("https")),
            b => format!("{kind} {:.20?}", b),
        });
        println!("voice: sent {:?} in {} ms, echo {what:?}", id.map(|i| i != 0), start.elapsed().as_millis());
        if let Some(v) = id.filter(|i| *i != 0) {
            let start = Instant::now();
            engine.send(Cmd::Forward { from: t, id: v, to: vec![t] });
            let (mut sent, mut kind) = (None, None);
            wait(20, &mut |e| {
                match e {
                    Event::Sent { thread, id: i, .. } if thread == t => sent = Some(i != 0),
                    Event::Updated { thread, msg } if thread == t && msg.id != v => {
                        kind = Some((msg.msg_type, matches!(msg.body, Body::Voice { ms: 2000, .. })))
                    }
                    Event::Notice(n) => println!("notice: {n}"),
                    _ => {}
                }
                sent.is_some() && kind.is_some()
            });
            println!(
                "voice forwarded: sent {sent:?}, (type, length kept) {kind:?} in {} ms",
                start.elapsed().as_millis()
            );
        }
    }
}
