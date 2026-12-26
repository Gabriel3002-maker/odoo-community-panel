//! SSH door into an environment's container (not into the server). One key per environment, made by
//! the panel and shown once; only the addresses on the environment's list may use it. A connection
//! gets what the panel's own terminal gets: a shell, single commands and file copy over SFTP, all
//! inside the container, as the `odoo` user. No port, agent or display forwarding.

pub mod allow;
pub mod api;
mod sftp;

use crate::{
    models::{env_ssh, instance, ssh_host_key},
    AppState,
};
use russh::{
    keys::{ssh_key::LineEnding, Algorithm, HashAlg, PrivateKey},
    server::{Auth, Config, Handler, Msg, Server, Session},
    Channel, ChannelId, Disconnect, Pty,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

/// Failed attempts one address may make before it is turned away for a while.
const MAX_FAILURES: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Connections one environment accepts at the same time.
const MAX_CONNECTIONS: usize = 5;
/// Channels (shells, commands, file transfers) one connection may have open.
const MAX_CHANNELS: usize = 6;
/// How often a connection checks that its key and address are still allowed.
const RECHECK: Duration = Duration::from_secs(20);
const MAX_COMMAND: usize = 8 * 1024;
/// How long a connection from the same address to the same environment goes unrecorded after one was.
const NOTE_EVERY: Duration = Duration::from_secs(10 * 60);

/// Connections the door has open at once, whoever they belong to. Every one holds a file descriptor of
/// the panel's process, which also serves the web: a flood of idle sockets must not use them all up.
const MAX_TOTAL_CONNECTIONS: usize = 200;
/// Connections one address may have open at once (scp and sftp open one each).
const MAX_CONNECTIONS_PER_IP: usize = 20;
/// How long a connection has to finish signing in before it is dropped, as sshd's LoginGraceTime.
const SIGN_IN_TIME: Duration = Duration::from_secs(120);
/// How often a failing `accept` is written to the log.
const ACCEPT_LOG_EVERY: Duration = Duration::from_secs(30);

/// Open connections, in total and per address.
#[derive(Default)]
struct OpenConnections {
    total: usize,
    per_ip: HashMap<IpAddr, usize>,
}

/// What the connections of all clients have in common.
#[derive(Default)]
pub struct Limits {
    connections: Mutex<OpenConnections>,
    failures: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    open: Mutex<HashMap<Uuid, usize>>,
    /// When a connection from an address to an environment was last written to its history.
    noted: Mutex<HashMap<(Uuid, IpAddr), Instant>>,
}

impl Limits {
    /// Whether this connection deserves a line in the history: the first from that address to that
    /// environment in a while.
    fn should_note(&self, env: Uuid, ip: IpAddr) -> bool {
        let mut map = self.noted.lock().unwrap();
        if map.len() > 10_000 {
            map.retain(|_, t| t.elapsed() < NOTE_EVERY);
        }
        match map.get(&(env, ip)) {
            Some(t) if t.elapsed() < NOTE_EVERY => false,
            _ => {
                map.insert((env, ip), Instant::now());
                true
            }
        }
    }

    fn blocked(&self, ip: IpAddr) -> bool {
        let mut map = self.failures.lock().unwrap();
        let list = map.entry(ip).or_default();
        list.retain(|t| t.elapsed() < FAILURE_WINDOW);
        let blocked = list.len() >= MAX_FAILURES;
        if list.is_empty() {
            map.remove(&ip);
        }
        blocked
    }

    fn failed(&self, ip: IpAddr) {
        let mut map = self.failures.lock().unwrap();
        if map.len() > 10_000 {
            map.retain(|_, l| l.iter().any(|t| t.elapsed() < FAILURE_WINDOW));
        }
        map.entry(ip).or_default().push(Instant::now());
    }

    /// A place for one more connection from `ip`, or `None` when the door or that address is full.
    fn take_connection(self: &Arc<Self>, ip: IpAddr) -> Option<OpenGuard> {
        let mut open = self.connections.lock().unwrap();
        let from_ip = open.per_ip.get(&ip).copied().unwrap_or(0);
        if open.total >= MAX_TOTAL_CONNECTIONS || from_ip >= MAX_CONNECTIONS_PER_IP {
            return None;
        }
        open.total += 1;
        open.per_ip.insert(ip, from_ip + 1);
        Some(OpenGuard {
            limits: self.clone(),
            ip,
        })
    }

    fn take_slot(self: &Arc<Self>, env: Uuid) -> Option<Slot> {
        let mut open = self.open.lock().unwrap();
        let n = open.entry(env).or_insert(0);
        if *n >= MAX_CONNECTIONS {
            return None;
        }
        *n += 1;
        Some(Slot {
            limits: self.clone(),
            env,
        })
    }
}

/// One of the door's connection places, given back when the connection ends.
struct OpenGuard {
    limits: Arc<Limits>,
    ip: IpAddr,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        let mut open = self.limits.connections.lock().unwrap();
        open.total = open.total.saturating_sub(1);
        if let Some(n) = open.per_ip.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                open.per_ip.remove(&self.ip);
            }
        }
    }
}

/// One of an environment's connection places, given back when the connection ends.
struct Slot {
    limits: Arc<Limits>,
    env: Uuid,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut open = self.limits.open.lock().unwrap();
        if let Some(n) = open.get_mut(&self.env) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                open.remove(&self.env);
            }
        }
    }
}

/// What the key of an environment is allowed to do right now, or why not.
pub async fn authorize(
    s: &AppState,
    env_name: &str,
    fingerprint: &str,
    ip: IpAddr,
) -> Option<(instance::Model, env_ssh::Model)> {
    let env = instance::Entity::find()
        .filter(instance::Column::Name.eq(env_name))
        .one(&s.db)
        .await
        .ok()??;
    let row = env_ssh::Entity::find_by_id(env.id).one(&s.db).await.ok()??;
    if row.fingerprint.is_empty() || row.fingerprint != fingerprint {
        return None;
    }
    let list = allow::parse_list(&row.allowed_ips).ok()?;
    allow::allows(&list, ip).then_some((env, row))
}

/// Whether a connection that signed in with `signed_in_with` may go on: the environment still has
/// that very key (not none, not a new one) and the address is still on its list.
fn may_continue(current_fingerprint: &str, allowed_ips: &str, signed_in_with: &str, ip: IpAddr) -> bool {
    !current_fingerprint.is_empty()
        && current_fingerprint == signed_in_with
        && allow::parse_list(allowed_ips).is_ok_and(|list| allow::allows(&list, ip))
}

/// The check of `may_continue` against what the database holds now. A database error is an `Err`,
/// not a "no": a hiccup must not drop everybody.
async fn authorize_checked(
    s: &AppState,
    env: &instance::Model,
    signed_in_with: &str,
    ip: IpAddr,
) -> Result<bool, sea_orm::DbErr> {
    let Some(row) = env_ssh::Entity::find_by_id(env.id).one(&s.db).await? else {
        return Ok(false);
    };
    Ok(may_continue(&row.fingerprint, &row.allowed_ips, signed_in_with, ip))
}

pub async fn run(s: AppState) {
    let port = s.config.ssh_port;
    if port == 0 {
        return;
    }
    let key = match host_key(&s).await {
        Ok(k) => k,
        Err(e) => {
            log::error!("ssh: no se pudo preparar la clave del servidor: {e}");
            return;
        }
    };
    let config = Config {
        keys: vec![key],
        inactivity_timeout: Some(Duration::from_secs(30 * 60)),
        auth_rejection_time: Duration::from_secs(2),
        auth_rejection_time_initial: Some(Duration::from_millis(0)),
        max_auth_attempts: 3,
        ..Default::default()
    };
    let mut door = Door {
        s,
        limits: Arc::new(Limits::default()),
    };
    let config = Arc::new(config);
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
        Ok(l) => l,
        Err(e) => {
            log::error!("ssh: no se pudo abrir el puerto {port}: {e}");
            return;
        }
    };
    log::info!("ssh: escuchando en el puerto {port}");
    // The accept loop is our own: russh's ends for good the first time `accept` fails (out of file
    // descriptors, say), which a flood of idle connections could make happen.
    let mut last_logged: Option<Instant> = None;
    loop {
        let (socket, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                if !matches!(last_logged, Some(t) if t.elapsed() < ACCEPT_LOG_EVERY) {
                    log::error!("ssh: no se pudo aceptar una conexion: {e}");
                    last_logged = Some(Instant::now());
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        // Past the limits the connection is closed at once, before it costs anything more.
        let Some(guard) = door.limits.take_connection(peer.ip()) else {
            continue;
        };
        let (signed_in_tx, signed_in_rx) = tokio::sync::watch::channel(false);
        let mut handler = door.new_client(Some(peer));
        handler.signed_in = Some(signed_in_tx);
        let config = config.clone();
        tokio::spawn(async move {
            let _guard = guard;
            if config.nodelay {
                socket.set_nodelay(true).ok();
            }
            // One deadline for the whole sign-in: the greeting, the key exchange and the key.
            let deadline = tokio::time::Instant::now() + SIGN_IN_TIME;
            let started = tokio::time::timeout_at(deadline, russh::server::start_stream(config, socket, handler)).await;
            let Ok(Ok((_handle, session))) = started else {
                return;
            };
            tokio::pin!(session);
            let too_slow = async {
                tokio::time::sleep_until(deadline).await;
                if *signed_in_rx.borrow() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = &mut session => {}
                () = too_slow => {}
            }
        });
    }
}

/// The server's identity: made the first time, kept after, so clients do not see it change.
async fn host_key(s: &AppState) -> Result<PrivateKey, String> {
    if let Some(row) = ssh_host_key::Entity::find_by_id(1)
        .one(&s.db)
        .await
        .map_err(|e| e.to_string())?
    {
        return PrivateKey::from_openssh(&row.private_key).map_err(|e| e.to_string());
    }
    let key = PrivateKey::random(&mut rand10::rng(), Algorithm::Ed25519).map_err(|e| e.to_string())?;
    let text = key.to_openssh(LineEnding::LF).map_err(|e| e.to_string())?;
    ssh_host_key::ActiveModel {
        id: Set(1),
        private_key: Set(text.to_string()),
    }
    .insert(&s.db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(key)
}

#[derive(Clone)]
struct Door {
    s: AppState,
    limits: Arc<Limits>,
}

impl Server for Door {
    type Handler = Conn;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> Conn {
        Conn {
            s: self.s.clone(),
            limits: self.limits.clone(),
            peer: peer.map(|p| p.ip()),
            access: None,
            slot: None,
            pending: HashMap::new(),
            ptys: HashMap::new(),
            live: HashMap::new(),
            watcher: None,
            signed_in: None,
        }
    }
}

struct Access {
    env: instance::Model,
    /// The key this connection signed in with: a new key for the environment must end it.
    fingerprint: String,
}

/// A shell or command that runs: where its input goes, and which Docker exec it is.
struct Live {
    input: Pin<Box<dyn AsyncWrite + Send>>,
    tty: bool,
}

struct Conn {
    s: AppState,
    limits: Arc<Limits>,
    peer: Option<IpAddr>,
    access: Option<Access>,
    slot: Option<Slot>,
    /// Channels opened and not yet asked for anything.
    pending: HashMap<ChannelId, Channel<Msg>>,
    ptys: HashMap<ChannelId, (u32, u32)>,
    live: HashMap<ChannelId, Live>,
    watcher: Option<tokio::task::JoinHandle<()>>,
    /// Tells the task that owns the connection that it signed in, so it is not dropped for being slow.
    signed_in: Option<tokio::sync::watch::Sender<bool>>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(w) = self.watcher.take() {
            w.abort();
        }
        // Interrupt what still runs, as the panel's terminal does when it is closed.
        let live: Vec<Live> = self.live.drain().map(|(_, l)| l).collect();
        if !live.is_empty() {
            tokio::spawn(async move {
                for mut l in live {
                    let bytes: &[u8] = if l.tty { b"\x03\nexit\n" } else { b"" };
                    l.input.write_all(bytes).await.ok();
                    l.input.shutdown().await.ok();
                }
            });
        }
    }
}

impl Conn {
    /// The environment this connection was let into.
    fn env(&self) -> Option<&instance::Model> {
        self.access.as_ref().map(|a| &a.env)
    }

    fn channels(&self) -> usize {
        self.pending.len() + self.live.len()
    }

    /// Starts `cmd` (a shell when `None`) and pumps its output to the client.
    async fn start(
        &mut self,
        channel: ChannelId,
        command: Option<String>,
        session: &mut Session,
    ) -> Result<bool, russh::Error> {
        let Some(env) = self.env().cloned() else {
            return Ok(false);
        };
        let tty = self.ptys.contains_key(&channel);
        if self.s.orchestrator.status(&env.name).await != "running" {
            // Accepted and answered like a command that failed, so the client shows the reason.
            session.channel_success(channel)?;
            session.extended_data(
                channel,
                1,
                "el entorno esta apagado: enciendelo desde el panel\r\n"
                    .as_bytes()
                    .to_vec(),
            )?;
            session.exit_status_request(channel, 1)?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(true);
        }
        let opened = match &command {
            None => self.s.orchestrator.open_shell(&env.name, &env.db_password).await,
            Some(c) => {
                self.s
                    .orchestrator
                    .open_command(&env.name, &env.db_password, c, tty)
                    .await
            }
        };
        let shell = match opened {
            Ok(shell) => shell,
            Err(e) => {
                log::warn!("ssh: no se pudo abrir la sesion en {}: {e}", env.name);
                return Ok(false);
            }
        };
        if let Some((cols, rows)) = self.ptys.get(&channel) {
            let to16 = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
            self.s
                .orchestrator
                .resize_shell(&shell.exec_id, to16(*cols), to16(*rows))
                .await;
        }
        self.live.insert(
            channel,
            Live {
                input: shell.input,
                tty: command.is_none() || tty,
            },
        );
        // The client hears "yes" before any output.
        session.channel_success(channel)?;
        let handle = session.handle();
        let s = self.s.clone();
        let exec_id = shell.exec_id;
        let mut output = shell.output;
        tokio::spawn(async move {
            use futures_util::StreamExt;
            while let Some(Ok(chunk)) = output.next().await {
                let sent = match chunk {
                    bollard::container::LogOutput::StdErr { message } => {
                        handle.extended_data(channel, 1, message.to_vec()).await
                    }
                    other => handle.data(channel, other.into_bytes().to_vec()).await,
                };
                if sent.is_err() {
                    return;
                }
            }
            let code = s.orchestrator.exit_code(&exec_id).await.unwrap_or(0);
            handle
                .exit_status_request(channel, u32::try_from(code).unwrap_or(1))
                .await
                .ok();
            handle.eof(channel).await.ok();
            handle.close(channel).await.ok();
        });
        Ok(true)
    }
}

impl Handler for Conn {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let Some(ip) = self.peer else { return Ok(Auth::reject()) };
        if self.limits.blocked(ip) {
            return Ok(Auth::reject());
        }
        let fingerprint = key.public_key.fingerprint(HashAlg::Sha256).to_string();
        // Always the same answer, whether the environment, the key or the address is what failed.
        let Some((env, _)) = authorize(&self.s, user, &fingerprint, ip).await else {
            self.limits.failed(ip);
            return Ok(Auth::reject());
        };
        let Some(slot) = self.limits.take_slot(env.id) else {
            return Ok(Auth::reject());
        };
        self.slot = Some(slot);
        // One line per address and environment every few minutes: scp, sftp and every command open a
        // connection each, and the history would drown in them.
        if self.limits.should_note(env.id, ip) {
            crate::activity::record_as(
                &self.s,
                env.project_id,
                Some(&env),
                None,
                "clave SSH",
                "ssh",
                format!("conexion SSH desde {ip} con la clave {fingerprint}"),
            )
            .await;
        }
        self.access = Some(Access { env, fingerprint });
        Ok(Auth::Accept)
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> Result<(), Self::Error> {
        if let Some(tx) = &self.signed_in {
            tx.send(true).ok();
        }
        let (Some(env), Some(ip)) = (self.env().cloned(), self.peer) else {
            return Ok(());
        };
        let Some(signed_in_with) = self.access.as_ref().map(|a| a.fingerprint.clone()) else {
            return Ok(());
        };
        // Taking the key away, replacing it, changing the list of addresses or deleting the
        // environment ends the connection within moments.
        let handle = session.handle();
        let s = self.s.clone();
        self.watcher = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(RECHECK);
            tick.tick().await;
            loop {
                tick.tick().await;
                // A database error counts as "still allowed": a hiccup must not drop everybody.
                let ok = authorize_checked(&s, &env, &signed_in_with, ip).await.unwrap_or(true);
                if !ok {
                    handle
                        .disconnect(Disconnect::ByApplication, "acceso retirado".into(), "es".into())
                        .await
                        .ok();
                    return;
                }
            }
        }));
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.access.is_none() || self.channels() >= MAX_CHANNELS {
            return Ok(());
        }
        let id = channel.id();
        reply.accept().await;
        self.pending.insert(id, channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ptys.insert(channel, (col_width, row_height));
        session.channel_success(channel)
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ptys.insert(channel, (col_width, row_height));
        session.channel_success(channel)
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.pending.remove(&channel);
        if self.start(channel, None, session).await? {
            Ok(())
        } else {
            session.channel_failure(channel)?;
            session.close(channel)
        }
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.pending.remove(&channel);
        let command = String::from_utf8(data.to_vec()).ok().filter(|c| c.len() <= MAX_COMMAND);
        let Some(command) = command else {
            session.channel_failure(channel)?;
            return session.close(channel);
        };
        if self.start(channel, Some(command), session).await? {
            Ok(())
        } else {
            session.channel_failure(channel)?;
            session.close(channel)
        }
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let (Some(env), Some(pending)) = (self.env().cloned(), self.pending.remove(&channel)) else {
            return session.channel_failure(channel);
        };
        if name != "sftp" {
            return session.channel_failure(channel);
        }
        session.channel_success(channel)?;
        let handler = sftp::Sftp::new(self.s.clone(), env);
        // The SFTP server runs on one end of a pipe and the channel is joined to the other. When the
        // client is done the exit status is sent, as sshd does: scp counts a channel that closes
        // without one as a failed copy.
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        russh_sftp::server::run(theirs, handler).await;
        let mut stream = pending.into_stream();
        let handle = session.handle();
        tokio::spawn(async move {
            let mut ours = ours;
            tokio::io::copy_bidirectional(&mut stream, &mut ours).await.ok();
            handle.exit_status_request(channel, 0).await.ok();
            handle.eof(channel).await.ok();
            handle.close(channel).await.ok();
        });
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(live) = self.live.get_mut(&channel) {
            if live.input.write_all(data).await.is_err() || live.input.flush().await.is_err() {
                self.live.remove(&channel);
            }
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        if let Some(live) = self.live.get_mut(&channel) {
            if !live.tty {
                live.input.shutdown().await.ok();
            }
        }
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _session: &mut Session) -> Result<(), Self::Error> {
        self.pending.remove(&channel);
        self.ptys.remove(&channel);
        if let Some(mut live) = self.live.remove(&channel) {
            let bytes: &[u8] = if live.tty { b"\x03\nexit\n" } else { b"" };
            live.input.write_all(bytes).await.ok();
            live.input.shutdown().await.ok();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_turned_away_after_too_many_failures() {
        let limits = Limits::default();
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        for _ in 0..MAX_FAILURES - 1 {
            limits.failed(ip);
        }
        assert!(!limits.blocked(ip));
        limits.failed(ip);
        assert!(limits.blocked(ip));
        assert!(!limits.blocked("203.0.113.8".parse().unwrap()));
    }

    #[test]
    fn a_connection_ends_when_its_key_is_replaced_or_its_address_leaves_the_list() {
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        // Same key, address on the list: it goes on.
        assert!(may_continue("SHA256:old", "203.0.113.7", "SHA256:old", ip));
        // A new key for the environment: the old connection must not survive it.
        assert!(!may_continue("SHA256:new", "203.0.113.7", "SHA256:old", ip));
        // Key taken away.
        assert!(!may_continue("", "203.0.113.7", "SHA256:old", ip));
        // Address no longer listed, or the list emptied.
        assert!(!may_continue("SHA256:old", "198.51.100.0/24", "SHA256:old", ip));
        assert!(!may_continue("SHA256:old", "", "SHA256:old", ip));
    }

    #[test]
    fn a_repeated_connection_is_noted_once() {
        let limits = Limits::default();
        let (env, other) = (Uuid::new_v4(), Uuid::new_v4());
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        assert!(limits.should_note(env, ip));
        assert!(!limits.should_note(env, ip));
        // Another address or another environment is its own story.
        assert!(limits.should_note(env, "203.0.113.8".parse().unwrap()));
        assert!(limits.should_note(other, ip));
    }

    #[test]
    fn the_door_and_each_address_take_a_limited_number_of_connections() {
        let limits = Arc::new(Limits::default());
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let mut held: Vec<_> = (0..MAX_CONNECTIONS_PER_IP)
            .filter_map(|_| limits.take_connection(ip))
            .collect();
        assert_eq!(held.len(), MAX_CONNECTIONS_PER_IP);
        // That address is full, another is not.
        assert!(limits.take_connection(ip).is_none());
        assert!(limits.take_connection("203.0.113.8".parse().unwrap()).is_some());
        // A place given back can be used again.
        held.pop();
        assert!(limits.take_connection(ip).is_some());
        // Many addresses cannot go past the door's own total.
        let many: Vec<_> = (0..=255u8)
            .flat_map(|b| (0..2u8).map(move |a| IpAddr::from([198, 51, a, b])))
            .filter_map(|addr| limits.take_connection(addr))
            .collect();
        let total = limits.connections.lock().unwrap().total;
        assert_eq!(total, MAX_TOTAL_CONNECTIONS);
        assert!(many.len() < 512);
        drop(many);
        drop(held);
        assert_eq!(limits.connections.lock().unwrap().total, 0);
        assert!(limits.connections.lock().unwrap().per_ip.is_empty());
    }

    #[test]
    fn an_environment_takes_a_limited_number_of_connections() {
        let limits = Arc::new(Limits::default());
        let env = Uuid::new_v4();
        let slots: Vec<_> = (0..MAX_CONNECTIONS).filter_map(|_| limits.take_slot(env)).collect();
        assert_eq!(slots.len(), MAX_CONNECTIONS);
        assert!(limits.take_slot(env).is_none());
        // Another environment is not affected, and a freed place can be used again.
        assert!(limits.take_slot(Uuid::new_v4()).is_some());
        drop(slots);
        assert!(limits.take_slot(env).is_some());
    }
}
