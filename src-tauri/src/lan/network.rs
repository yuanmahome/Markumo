use super::{
    save_json, storage, valid_name,
    wire::{Channel, Reply, Request},
    Hub, Pairing, Peer, Result, PORT,
};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    sync::{atomic::Ordering, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
struct Beacon {
    markumo: u8,
    id: String,
    name: String,
}

fn lan(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || (cfg!(test) && ip.is_loopback())
}

// Tailscale uses RFC 6598 shared address space. It is also used by other
// networks, so only allow direct connections here, never UDP discovery.
fn shared(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [100, 64..=127, _, _])
}

fn direct(ip: Ipv4Addr) -> bool {
    lan(ip) || shared(ip)
}

pub(super) fn accepts(stream: &TcpStream, peer: Ipv4Addr) -> bool {
    // Don't admit CGNAT traffic arriving on an unrelated LAN/public address.
    lan(peer)
        || (shared(peer)
            && matches!(stream.local_addr(), Ok(SocketAddr::V4(local)) if shared(*local.ip())))
}

fn primary_lan_ip() -> Option<Ipv4Addr> {
    // Ask the OS which source address its default route would use. UDP connect
    // to a documentation address only selects a route; no datagram is sent.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(addr) if addr.ip().is_private() => Some(*addr.ip()),
        _ => None,
    }
}

fn address_order(ip: Ipv4Addr, primary: Option<Ipv4Addr>) -> (u8, Ipv4Addr) {
    let rank = if ip.is_private() {
        u8::from(Some(ip) != primary)
    } else if shared(ip) {
        2
    } else {
        3 // Link-local
    };
    (rank, ip)
}

fn interfaces() -> Vec<if_addrs::Ifv4Addr> {
    let mut ips: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|iface| !iface.is_loopback() && iface.oper_status != if_addrs::IfOperStatus::Down)
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v) if direct(v.ip) => Some(v),
            _ => None,
        })
        .collect();
    let primary = if ips.iter().filter(|v| v.ip.is_private()).count() > 1 {
        primary_lan_ip()
    } else {
        None
    };
    ips.sort_by_key(|v| address_order(v.ip, primary));
    ips.dedup_by_key(|v| v.ip);
    ips
}

impl Hub {
    pub(super) fn start(self: &Arc<Self>) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if self.epoch.load(Ordering::Acquire) % 2 == 1 {
            return Ok(());
        }
        let addr = (Ipv4Addr::UNSPECIFIED, PORT);
        let listener = TcpListener::bind(addr).map_err(|e| format!("无法监听 TCP {PORT}：{e}"))?;
        listener.set_nonblocking(true)?;
        let udp = UdpSocket::bind(addr).and_then(|socket| {
            socket.set_nonblocking(true)?;
            socket.set_broadcast(true)?;
            Ok(socket)
        });
        state.discovery_error = udp
            .as_ref()
            .err()
            .map(|_| "自动发现不可用，请使用 IP 配对".to_string())
            .unwrap_or_default();
        if !self.data.join("identity").try_exists()? {
            save_json(&self.data.join("identity"), &self.identity)?;
        }
        let mut config = state.config.clone();
        config.enabled = true;
        save_json(&self.data.join("settings.json"), &config)?;
        state.config = config;
        state.error.clear();
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let server = self.clone();
        thread::spawn(move || server.listen(epoch, listener, udp.ok()));
        let worker = self.clone();
        thread::spawn(move || worker.scheduler(epoch));
        Ok(())
    }

    pub(super) fn stop(&self) -> Result<()> {
        let _guard = self.writes.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        let mut config = state.config.clone();
        config.enabled = false;
        let persisted = save_json(&self.data.join("settings.json"), &config);
        state.config = config;
        if self.epoch.load(Ordering::Acquire) % 2 == 1 {
            self.epoch.fetch_add(1, Ordering::AcqRel);
        }
        state.pending = None;
        state.disconnect(None);
        state.seen.clear();
        state.reports.clear();
        state.addresses.clear();
        state.error.clear();
        state.discovery_error.clear();
        persisted
    }

    pub(super) fn advertise(&self, socket: Option<&UdpSocket>) {
        let ips = interfaces();
        let mut state = self.state.lock().unwrap();
        if !state.config.enabled {
            return;
        }
        state.addresses = ips.iter().map(|v| v.ip).collect();
        state.seen.retain(|_, (_, at)| at.elapsed().as_secs() < 15);
        let Some(socket) = socket else {
            return;
        };
        let beacon = Beacon {
            markumo: 1,
            name: state.config.name.clone(),
            id: self.identity.id.clone(),
        };
        drop(state);
        if let Ok(packet) = serde_json::to_vec(&beacon) {
            for ip in ips.into_iter().filter(|v| lan(v.ip)) {
                if let Some(address) = ip.broadcast {
                    let _ = socket.send_to(&packet, (address, PORT));
                }
            }
        }
    }

    pub(super) fn discover(&self, socket: &UdpSocket) {
        let mut packet = [0; 512];
        for _ in 0..32 {
            let Ok((n, SocketAddr::V4(addr))) = socket.recv_from(&mut packet) else {
                break;
            };
            if !lan(*addr.ip()) {
                continue;
            }
            let Ok(Beacon {
                markumo: 1,
                id,
                name,
            }) = serde_json::from_slice(&packet[..n])
            else {
                continue;
            };
            if !valid_name(&name)
                || id == self.identity.id
                || id.len() != 64
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let mut state = self.state.lock().unwrap();
            // A LAN announcement must not redirect a peer paired by overlay IP.
            if state
                .config
                .peers
                .iter()
                .any(|p| p.id == id && shared(p.ip))
            {
                continue;
            }
            if state.config.enabled && (state.seen.len() < 128 || state.seen.contains_key(&id)) {
                // This is only an address hint. A beacon never confers access.
                state.seen.insert(
                    id.clone(),
                    (
                        Peer {
                            id,
                            name,
                            ip: *addr.ip(),
                        },
                        Instant::now(),
                    ),
                );
            }
        }
    }

    fn listen(self: Arc<Self>, epoch: usize, listener: TcpListener, udp: Option<UdpSocket>) {
        let mut next = Instant::now();
        while self.active(epoch) {
            if Instant::now() >= next {
                self.advertise(udp.as_ref());
                next = Instant::now() + Duration::from_secs(4);
            }
            if let Some(socket) = &udp {
                self.discover(socket);
            }
            for _ in 0..12 {
                match listener.accept() {
                    Ok((stream, SocketAddr::V4(addr)))
                        if accepts(&stream, *addr.ip())
                            && self.clients.load(Ordering::Relaxed) < 8 =>
                    {
                        self.clients.fetch_add(1, Ordering::Relaxed);
                        let server = self.clone();
                        thread::spawn(move || {
                            let _ = server.serve(epoch, stream, *addr.ip());
                            server.clients.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    _ => (),
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn track(&self, channel: &Channel, epoch: usize) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if !self.active(epoch) {
            return Err("互联已关闭".into());
        }
        state
            .connections
            .retain(|(_, socket)| socket.strong_count() != 0);
        state
            .connections
            .push((channel.peer.clone(), Arc::downgrade(&channel.stream)));
        Ok(())
    }

    fn dial(&self, ip: Ipv4Addr) -> Result<Channel> {
        let epoch = self.epoch.load(Ordering::Acquire);
        if !self.active(epoch) {
            return Err("互联已关闭".into());
        }
        if !direct(ip) {
            return Err("请输入局域网或 Tailscale 的 IPv4 地址".into());
        }
        #[cfg(not(test))]
        let port = PORT;
        #[cfg(test)]
        let port = self.port.load(Ordering::Relaxed);
        let timeout = Duration::from_secs(if shared(ip) { 8 } else { 3 });
        let stream = TcpStream::connect_timeout(&SocketAddrV4::new(ip, port).into(), timeout)
            .map_err(|_| {
                if shared(ip) {
                    "无法连接，请确认两端的 Tailscale 可互通，且均已开启局域网互联"
                } else {
                    "设备离线或连接失败，稍后可重试"
                }
            })?;
        let channel = Channel::open(stream, &self.identity, true)?;
        self.track(&channel, epoch)?;
        Ok(channel)
    }

    pub(super) fn connect(&self, id: &str) -> Result<Channel> {
        let peer = self.peer(id)?;
        let ip = self
            .state
            .lock()
            .unwrap()
            .seen
            .get(id)
            .map(|(p, _)| p.ip)
            .unwrap_or(peer.ip);
        let channel = self.dial(ip)?;
        if channel.peer != id {
            return Err("设备身份不符，请重新核对配对".into());
        }
        self.peer(id)?;
        self.state
            .lock()
            .unwrap()
            .seen
            .insert(id.to_owned(), (Peer { ip, ..peer }, Instant::now()));
        Ok(channel)
    }

    pub(super) fn pair(&self, ip: Ipv4Addr, expected: Option<&str>) -> Result<()> {
        let epoch = self.epoch.load(Ordering::Acquire);
        if !self.active(epoch) {
            return Err("请先开启局域网互联".into());
        }
        let mut channel = self.dial(ip)?;
        if expected.is_some_and(|id| id != channel.peer) {
            return Err("发现的设备已变化，请重试".into());
        }
        let name = self.state.lock().unwrap().config.name.clone();
        let Reply::Pair(remote) = channel.request(Request::Pair(name), None)? else {
            return Err("配对失败".into());
        };
        self.confirm(epoch, &mut channel, ip, remote)
    }

    fn confirm(
        &self,
        epoch: usize,
        channel: &mut Channel,
        ip: Ipv4Addr,
        name: String,
    ) -> Result<()> {
        if !valid_name(&name) {
            return Err("设备名称无效".into());
        }
        let (decision, rx) = mpsc::sync_channel(1);
        {
            let mut state = self.state.lock().unwrap();
            if state.pending.is_some() || !self.active(epoch) {
                return Err("已有配对请求或互联已关闭".into());
            }
            state.pending = Some(Pairing {
                name: name.clone(),
                ip,
                code: channel.code.clone(),
                waiting: false,
                decision,
            });
        }
        self.notice("请在“设备”中核对两台电脑上的配对码");
        let result: Result<()> = (|| {
            let approved = rx.recv_timeout(Duration::from_secs(90)).unwrap_or(false);
            channel.send(&approved)?;
            if !approved || !channel.read::<bool>(8)? {
                return Err("配对已取消或超时".into());
            }
            let id = channel.peer.clone();
            let peer = Peer {
                id: id.clone(),
                name,
                ip,
            };
            self.update(|cfg| {
                if !self.active(epoch) || !cfg.enabled {
                    return Err("互联已关闭".into());
                }
                cfg.peers.retain(|p| p.id != id);
                cfg.peers.push(peer.clone());
                Ok(())
            })?;
            self.state
                .lock()
                .unwrap()
                .seen
                .insert(id, (peer, Instant::now()));
            Ok(())
        })();
        let mut state = self.state.lock().unwrap();
        if state
            .pending
            .as_ref()
            .is_some_and(|p| p.code == channel.code)
        {
            state.pending = None;
            state.error = result
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
        }
        result
    }

    pub(super) fn serve(&self, epoch: usize, stream: TcpStream, ip: Ipv4Addr) -> Result<()> {
        let mut channel = Channel::open(stream, &self.identity, false)?;
        self.track(&channel, epoch)?;
        let id = channel.peer.clone();
        for index in 0..20_002 {
            let request = channel.read::<Request>(8192)?;
            if !self.active(epoch) {
                return Err("互联已关闭".into());
            }
            if let Request::Pair(name) = request {
                if index != 0 {
                    return Err("无效的配对请求".into());
                }
                let own = self.state.lock().unwrap().config.name.clone();
                channel
                    .stream
                    .set_read_timeout(Some(Duration::from_secs(100)))?;
                channel.send(&Reply::Pair(own))?;
                return self.confirm(epoch, &mut channel, ip, name);
            }
            let Ok(peer) = self.peer(&id) else {
                channel.send(&Reply::Error("对方未授权此设备，请重新配对".into()))?;
                return Ok(());
            };
            if index == 0 {
                channel
                    .stream
                    .set_read_timeout(Some(Duration::from_secs(120)))?;
                self.state
                    .lock()
                    .unwrap()
                    .seen
                    .insert(id.clone(), (Peer { ip, ..peer }, Instant::now()));
            }
            if let Err(e) = self.reply(&mut channel, request) {
                let message = if e.is::<std::io::Error>()
                    || e.is::<crate::workspace::guard::GuardError>()
                    || e.is::<crate::files::FileError>()
                {
                    "对方无法访问文件，请检查目录".into()
                } else {
                    e.to_string()
                };
                let _ = channel.send(&Reply::Error(message));
                return Err(e);
            }
        }
        Ok(())
    }

    fn reply(&self, channel: &mut Channel, request: Request) -> Result<()> {
        let peer = channel.peer.clone();
        let id = peer.as_str();
        let reply = match request {
            Request::Pair(_) => unreachable!(),
            Request::Shares => {
                let state = self.state.lock().unwrap();
                Reply::Shares(
                    state
                        .config
                        .shares
                        .iter()
                        .filter(|s| s.peer == id)
                        .map(|s| s.remote())
                        .collect(),
                )
            }
            Request::List { root, dir } => {
                Reply::List(storage::list(&self.share(id, &root)?.dir, &dir)?)
            }
            Request::Index { root } => {
                let manifest = self.index.scan(&self.share(id, &root)?.dir)?;
                self.share(id, &root)?;
                Reply::Index(manifest)
            }
            Request::Get { root, path } => {
                let data = storage::read(&self.share(id, &root)?.dir, &path)?;
                self.share(id, &root)?;
                channel.send(&Reply::File)?;
                return channel.send_bytes(&data);
            }
            Request::Send { name } => {
                storage::name(&name)?;
                let bytes = channel.read_bytes(storage::LIMIT)?;
                self.receive(id, &name, &bytes)?;
                Reply::Ok
            }
            Request::Put {
                root,
                path,
                expected,
            } => {
                storage::validate(&path, true)?;
                let bytes = channel.read_bytes(storage::LIMIT)?;
                let _guard = self.writes.lock().unwrap();
                let share = self.share(id, &root)?;
                if !share.writable {
                    return Err("对方仅允许读取此目录".into());
                }
                storage::put(&share.dir, &path, expected.as_deref(), &bytes)?;
                Reply::Ok
            }
        };
        channel.send(&reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_lan_precedes_virtual_and_tailscale_addresses() {
        let ethernet = Ipv4Addr::new(192, 168, 5, 6);
        let vm = Ipv4Addr::new(172, 17, 240, 1);
        let overlay = Ipv4Addr::new(100, 67, 0, 78);
        let link = Ipv4Addr::new(169, 254, 8, 9);
        let mut ips = [overlay, vm, link, ethernet];
        ips.sort_by_key(|ip| address_order(*ip, Some(ethernet)));
        assert_eq!(ips, [ethernet, vm, overlay, link]);
        for primary in [None, Some(overlay)] {
            assert!(address_order(ethernet, primary) < address_order(overlay, primary));
            assert!(address_order(overlay, primary) < address_order(link, primary));
        }
    }

    #[test]
    fn shared_addresses_are_for_direct_connections_only() {
        for address in ["100.64.0.0", "100.67.0.78", "100.127.255.255"] {
            let ip = address.parse().unwrap();
            assert!(direct(ip));
            assert!(!lan(ip));
        }
        for address in [
            "100.63.255.255",
            "100.128.0.0",
            "1.1.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!direct(address.parse().unwrap()), "{address}");
        }
        for address in ["10.0.0.5", "172.17.240.1", "192.168.5.6", "169.254.8.9"] {
            let ip = address.parse().unwrap();
            assert!(direct(ip) && lan(ip));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        assert!(!accepts(&stream, "100.67.0.78".parse().unwrap()));
    }
}
