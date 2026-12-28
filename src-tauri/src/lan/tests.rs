use super::*;
use std::{
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};
use wire::{Channel, Reply, Request};

fn instance(dir: &Path) -> Arc<Hub> {
    let hub = Hub::load(dir.join("lan"), None).unwrap();
    fs::create_dir_all(&hub.data).unwrap();
    save_json(&hub.data.join("identity"), &hub.identity).unwrap();
    hub.state.lock().unwrap().config.enabled = true;
    hub.epoch.store(1, Ordering::Release);
    hub
}

// Exercise real TCP with OS-selected loopback ports, without broadcasting
// anything or binding the production port on the test machine.
fn accept_once(hub: &Arc<Hub>, client: &Hub) -> thread::JoinHandle<()> {
    accept_at(hub, client, Ipv4Addr::LOCALHOST)
}

fn accept_at(hub: &Arc<Hub>, client: &Hub, ip: Ipv4Addr) -> thread::JoinHandle<()> {
    let listener = TcpListener::bind((ip, 0)).unwrap();
    client
        .port
        .store(listener.local_addr().unwrap().port(), Ordering::Relaxed);
    let server = hub.clone();
    thread::spawn(move || {
        let (stream, source) = listener.accept().unwrap();
        assert_eq!(source.ip(), ip);
        assert!(network::accepts(&stream, ip));
        // Windows inherits this mode from the nonblocking TCP listener.
        // Exercise that path even on platforms where accept defaults to blocking.
        stream.set_nonblocking(true).unwrap();
        let _ = server.serve(1, stream, ip);
    })
}

fn pending(hub: &Hub) -> (String, SyncSender<bool>) {
    for _ in 0..300 {
        if let Some(p) = &hub.state.lock().unwrap().pending {
            return (p.code.clone(), p.decision.clone());
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("missing confirmation screen")
}

fn pair(a: &Arc<Hub>, b: &Arc<Hub>, accept: bool) {
    pair_at(a, b, accept, Ipv4Addr::LOCALHOST)
}

fn pair_at(a: &Arc<Hub>, b: &Arc<Hub>, accept: bool, ip: Ipv4Addr) {
    let server = accept_at(a, b, ip);
    let client = b.clone();
    let call = thread::spawn(move || client.pair(ip, None));
    let (code1, one) = pending(a);
    let (code2, two) = pending(b);
    assert_eq!(code1, code2);
    assert_eq!(code1.len(), 16);
    one.send(true).unwrap();
    two.send(accept).unwrap();
    assert_eq!(call.join().unwrap().is_ok(), accept);
    server.join().unwrap();
    assert_eq!(a.peer(&b.identity.id).is_ok(), accept);
    assert_eq!(b.peer(&a.identity.id).is_ok(), accept);
}

#[test]
#[ignore = "requires a local Tailscale interface and MARKUMO_TEST_TAILSCALE_IPV4"]
fn pair_and_send_on_local_tailscale_address() {
    let ip: Ipv4Addr = std::env::var("MARKUMO_TEST_TAILSCALE_IPV4")
        .unwrap()
        .parse()
        .unwrap();
    assert!(matches!(ip.octets(), [100, 64..=127, _, _]));
    assert!(if_addrs::get_if_addrs()
        .unwrap()
        .iter()
        .any(|iface| iface.ip() == ip));
    let tmp = tempfile::tempdir().unwrap();
    let a = instance(&tmp.path().join("server"));
    let b = instance(&tmp.path().join("client"));
    b.advertise(None);
    assert!(b.state.lock().unwrap().addresses.contains(&ip));
    pair_at(&a, &b, true, ip);
    let b = instance(&tmp.path().join("client"));
    assert_eq!(b.peer(&a.identity.id).unwrap().ip, ip);
    let server = accept_at(&a, &b, ip);
    let mut channel = b.connect(&a.identity.id).unwrap();
    let reply = channel
        .request(
            Request::Send {
                name: "record.txt".into(),
            },
            Some(b"sample"),
        )
        .unwrap();
    assert!(matches!(reply, Reply::Ok));
    drop(channel);
    server.join().unwrap();
    assert_eq!(fs::read(a.inbox().join("record.txt")).unwrap(), b"sample");
}

#[test]
fn lan_beacon_cannot_replace_manual_overlay_address() {
    use std::net::UdpSocket;
    let tmp = tempfile::tempdir().unwrap();
    let hub = instance(tmp.path());
    let id = "a".repeat(64);
    hub.state.lock().unwrap().config.peers.push(Peer {
        id: id.clone(),
        name: "记录电脑".into(),
        ip: "100.67.0.78".parse().unwrap(),
    });
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let packet = serde_json::json!({"markumo":1, "name":"记录电脑", "id":id});
    socket
        .send_to(packet.to_string().as_bytes(), socket.local_addr().unwrap())
        .unwrap();
    hub.discover(&socket);
    assert!(!hub.state.lock().unwrap().seen.contains_key(&id));
}

#[test]
fn save_received_file_copies_original_bytes_and_protects_existing_files() {
    let tmp = tempfile::tempdir().unwrap();
    let hub = instance(tmp.path());
    hub.state.lock().unwrap().config.peers.push(Peer {
        id: "sender".into(),
        name: "记录电脑".into(),
        ip: Ipv4Addr::LOCALHOST,
    });
    let store = crate::commands::files::FileStore::default();
    let image = b"\x89PNG\r\n\x1a\n\x00\xff";
    let text = b"\xef\xbb\xbfrecord\r\n";
    let picture = hub.receive("sender", "截图.PNG", image).unwrap();
    let note = hub.receive("sender", "记录.txt", text).unwrap();
    hub.stop().unwrap();

    let copy = tmp.path().join("图片副本.PNG");
    hub.copy_receipt(&picture, tmp.path().join("图片副本"), &store)
        .unwrap();
    assert_eq!(fs::read(&copy).unwrap(), image);
    let renamed = tmp.path().join("备份.log");
    hub.copy_receipt(&note, renamed.clone(), &store).unwrap();
    assert_eq!(fs::read(&renamed).unwrap(), text);
    assert_eq!(fs::read(hub.inbox().join(&note)).unwrap(), text);
    assert!(hub
        .copy_receipt(&picture, hub.inbox().join(&picture), &store)
        .is_err());
    assert!(hub
        .copy_receipt(&picture, tmp.path().join("图片副本"), &store)
        .is_err());
    store
        .lock()
        .unwrap()
        .open_selected(renamed.clone(), None)
        .unwrap();
    assert!(hub.copy_receipt(&picture, renamed.clone(), &store).is_err());
    assert_eq!(fs::read(&renamed).unwrap(), text);

    fs::write(hub.inbox().join("未知.txt"), b"private").unwrap();
    let missing = tmp.path().join("不应创建.txt");
    assert!(hub
        .copy_receipt("未知.txt", missing.clone(), &store)
        .is_err());
    fs::remove_file(hub.inbox().join(&note)).unwrap();
    assert!(hub.copy_receipt(&note, missing.clone(), &store).is_err());
    assert!(!missing.exists());
}

#[test]
fn premature_disconnect_during_handshake_reports_connection_error() {
    use std::io::Write;
    let identity = Identity::generate().unwrap();
    for partial in [&[0][..], &[0, 4, 1][..]] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        server.write_all(partial).unwrap();
        server.shutdown(std::net::Shutdown::Write).unwrap();
        let Err(error) = Channel::open(client, &identity, true) else {
            panic!("accepted a truncated handshake")
        };
        assert!(error.to_string().contains("连接已中断"), "{error}");
    }
}

#[test]
fn pairing_browse_transfer_and_revoke() {
    let tmp = tempfile::tempdir().unwrap();
    let a = instance(&tmp.path().join("a"));
    let b = instance(&tmp.path().join("b"));
    let server = accept_once(&a, &b);
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, b.port.load(Ordering::Relaxed))).unwrap();
    let mut stranger = Channel::open(stream, &b.identity, true).unwrap();
    assert!(stranger.request(Request::Shares, None).is_err());
    server.join().unwrap();
    pair(&a, &b, false);
    pair(&a, &b, true);
    let folder = tmp.path().join("共享");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("记录.md"), "内容").unwrap();
    a.add_folder(&b.identity.id, &folder, None, false).unwrap();
    let server = accept_once(&a, &b);
    let mut conn = b.connect(&a.identity.id).unwrap();
    let Reply::Shares(roots) = conn.request(Request::Shares, None).unwrap() else {
        panic!()
    };
    assert_eq!(roots.len(), 1);
    let id = roots[0].id.clone();
    let Reply::List(entries) = conn
        .request(
            Request::List {
                root: id.clone(),
                dir: "".into(),
            },
            None,
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(entries[0].name, "记录.md");
    assert_eq!(conn.download(&id, "记录.md").unwrap(), "内容".as_bytes());
    let data = vec![123; 177_000];
    for _ in 0..2 {
        assert!(matches!(
            conn.request(
                Request::Send {
                    name: "草稿.txt".into()
                },
                Some(&data)
            )
            .unwrap(),
            Reply::Ok
        ));
    }
    assert_eq!(fs::read(a.inbox().join("草稿 (1).txt")).unwrap(), data);
    assert!(conn
        .request(
            Request::Put {
                root: id.clone(),
                path: "覆盖.md".into(),
                expected: None
            },
            Some(b"no")
        )
        .is_err());
    assert!(!folder.join("覆盖.md").exists());
    server.join().unwrap();
    assert!(a.share("someone-else", &id).is_err());
    let server = accept_once(&a, &b);
    let mut conn = b.connect(&a.identity.id).unwrap();
    assert!(conn.request(Request::Shares, None).is_ok());
    a.update(|cfg| {
        cfg.peers.clear();
        Ok(())
    })
    .unwrap();
    assert!(conn.download(&id, "记录.md").is_err());
    server.join().unwrap();
}

#[test]
fn sync_one_way_reconnect_two_way_conflict_and_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let a = instance(&tmp.path().join("a"));
    let b = instance(&tmp.path().join("b"));
    pair(&a, &b, true);
    let shared = tmp.path().join("source");
    let local = tmp.path().join("dest");
    fs::create_dir_all(shared.join("work")).unwrap();
    fs::create_dir(&local).unwrap();
    let src = shared.join("work/note.md");
    let dst = local.join("work/note.md");
    fs::write(&src, b"one").unwrap();
    fs::write(shared.join(".secret.txt"), b"private").unwrap();
    a.add_folder(&b.identity.id, &shared, None, true).unwrap();
    let remote = a.state.lock().unwrap().config.shares[0].remote();
    b.add_folder(&a.identity.id, &local, Some(remote), false)
        .unwrap();
    let run = |b: &Arc<Hub>| {
        let job = b.state.lock().unwrap().config.jobs[0].clone();
        let server = accept_once(&a, b);
        b.run_job(1, &job).unwrap();
        server.join().unwrap();
    };
    run(&b);
    assert_eq!(fs::read(&dst).unwrap(), b"one");
    assert!(!local.join(".secret.txt").exists());
    fs::write(local.join("private.md"), b"local").unwrap();
    run(&b);
    assert!(!shared.join("private.md").exists());
    fs::write(&src, b"edited offline").unwrap();
    let b = instance(&tmp.path().join("b"));
    run(&b);
    assert_eq!(fs::read(&dst).unwrap(), b"edited offline");
    b.update(|cfg| {
        cfg.jobs[0].both = true;
        Ok(())
    })
    .unwrap();
    fs::write(&dst, b"written on B").unwrap();
    run(&b);
    assert_eq!(fs::read(&src).unwrap(), b"written on B");
    fs::write(&src, b"remote version").unwrap();
    fs::write(&dst, b"local version").unwrap();
    run(&b);
    let copy = format!(
        "work/note (冲突-{}).md",
        &storage::digest(b"local version")[..10]
    );
    assert_eq!(fs::read(local.join(&copy)).unwrap(), b"local version");
    assert_eq!(fs::read(&dst).unwrap(), b"remote version");
    run(&b);
    assert_eq!(fs::read(shared.join(&copy)).unwrap(), b"local version");
    fs::remove_file(&src).unwrap();
    run(&b);
    assert_eq!(fs::read(&dst).unwrap(), b"remote version");
    assert_eq!(fs::read(&src).unwrap(), b"remote version");
}

#[test]
fn scoped_paths_and_conditional_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("notes");
    fs::create_dir(&base).unwrap();
    for rel in [
        "",
        "../x.md",
        "a/../x.md",
        "x.md:ads",
        r"\\server\share.txt",
        "C:/x.txt",
        "a//b.txt",
        "/foo.txt",
        ".git/config.json",
        "CON.txt",
        "a.exe",
        "foo.txt.",
    ] {
        assert!(storage::put(&base, rel, None, b"unsafe").is_err(), "{rel}");
    }
    assert!(storage::receive(&base, "../test", b"").is_err());
    storage::put(&base, "a/note.md", None, b"new").unwrap();
    assert!(storage::put(&base, "a/note.md", None, b"overwrite").is_err());
    assert!(storage::put(&base, "a/note.md", Some(&storage::digest(b"stale")), b"old").is_err());
    assert_eq!(storage::read(&base, "a/note.md").unwrap(), b"new");
    fs::hard_link(base.join("a/note.md"), base.join("alias.txt")).unwrap();
    assert!(storage::read(&base, "alias.txt").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(tmp.path(), base.join("escape")).unwrap();
        assert!(storage::put(&base, "escape/oops.md", None, b"no").is_err());
    }
}

#[test]
fn discovery_is_only_a_hint_and_shutdown_closes_connections() {
    use std::net::UdpSocket;
    let tmp = tempfile::tempdir().unwrap();
    let server = instance(&tmp.path().join("server"));
    let client = instance(&tmp.path().join("client"));
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let beacon = serde_json::json!({"markumo":1, "name":"记录电脑", "id":server.identity.id});
    sender
        .send_to(
            beacon.to_string().as_bytes(),
            receiver.local_addr().unwrap(),
        )
        .unwrap();
    client.discover(&receiver);
    assert!(client
        .state
        .lock()
        .unwrap()
        .seen
        .contains_key(&server.identity.id));
    assert!(client.peer(&server.identity.id).is_err());
    pair(&server, &client, true);
    let other = instance(&tmp.path().join("other"));
    let worker = accept_once(&other, &client);
    assert!(client.connect(&server.identity.id).is_err());
    worker.join().unwrap();
    let worker = accept_once(&server, &client);
    let mut conn = client.connect(&server.identity.id).unwrap();
    assert!(conn.request(Request::Shares, None).is_ok());
    server.stop().unwrap();
    assert!(conn.request(Request::Shares, None).is_err());
    worker.join().unwrap();
    let restored = Hub::load(server.data.clone(), None).unwrap();
    assert!(!restored.state.lock().unwrap().config.enabled);
}
