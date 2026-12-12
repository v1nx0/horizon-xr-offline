// SPDX-License-Identifier: MIT
//! Optional client-to-client VR poses for vanilla servers.
//!
//! The wire format and room naming interoperate with ViveCraft Back Server 1.1.2
//! (Kanashi and contributors, MIT). See THIRD_PARTY_NOTICES.md. This is deliberately
//! opt-in: enabling it sends the server address hash, profile UUID and tracked poses to
//! a third-party WebSocket relay. The relay is not trusted; every received pose is
//! validated and is accepted only for a player present in the connected server.

use super::*;
use base64::Engine as _;
use glam::{Quat, Vec3};
use horizon_client::headset as xr_headset;
use horizon_vivecraft::{network::Pose, player_model::RotInfo};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const ENDPOINT: &str = "wss://vivecraft-back-server.kanashi-project.space";
const MAGIC: u32 = 0x5643_4253;
const PACKET_VERSION: u8 = 1;
const POSE_PACKET: u8 = 1;
const SEND_EVERY: Duration = Duration::from_millis(50);
const STALE_AFTER: Duration = Duration::from_secs(2);
const RETRY_AFTER: Duration = Duration::from_secs(5);

pub(super) struct RelayPlayer {
    pub(super) rot: RotInfo,
    seen: Instant,
}

enum Command {
    Pose(Vec<u8>),
    Stop,
}

enum Event {
    Pose(u128, RotInfo),
    Leave(u128),
    Closed,
}

struct Session {
    address: String,
    uuid: u128,
    commands: mpsc::SyncSender<Command>,
    events: mpsc::Receiver<Event>,
    cancel: Arc<AtomicBool>,
}

pub(super) struct VrRelay {
    session: Option<Session>,
    pub(super) players: HashMap<u128, RelayPlayer>,
    last_send: Option<Instant>,
    retry_at: Instant,
}

impl Default for VrRelay {
    fn default() -> Self {
        Self {
            session: None,
            players: HashMap::new(),
            last_send: None,
            retry_at: Instant::now(),
        }
    }
}

impl Drop for VrRelay {
    fn drop(&mut self) {
        if let Some(s) = &self.session {
            s.cancel.store(true, Ordering::Relaxed);
            let _ = s.commands.try_send(Command::Stop);
        }
    }
}

impl VrRelay {
    fn stop(&mut self) {
        if let Some(s) = self.session.take() {
            s.cancel.store(true, Ordering::Relaxed);
            let _ = s.commands.try_send(Command::Stop);
        }
        self.players.clear();
        self.last_send = None;
    }

    fn connect(&mut self, address: &str, uuid: u128) -> bool {
        let room = room_name(address);
        // At most two poses wait while DNS, TLS or the network is slow. Old poses have no value,
        // and an unbounded queue here would otherwise grow for as long as a connection stalls.
        let (command_tx, command_rx) = mpsc::sync_channel(2);
        let (event_tx, event_rx) = mpsc::channel();
        let thread_address = address.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let spawned = std::thread::Builder::new()
            .name("vr-pose-relay".into())
            .spawn(move || relay_thread(&room, uuid, command_rx, event_tx, thread_cancel));
        if spawned.is_err() {
            return false;
        }
        self.session = Some(Session {
            address: thread_address,
            uuid,
            commands: command_tx,
            events: event_rx,
            cancel,
        });
        true
    }
}

impl Game<'_> {
    /// Connect, receive and send one pose at 20 Hz. Server-native VR protocols win and disable
    /// this external path for the session.
    pub(super) fn vr_relay_tick(&mut self) {
        let enabled = xr_headset::active()
            && self.settings.vr.bool("horizonVanillaVrRelay")
            && !self.vivecraft.net.server_has_vivecraft
            && !self.visor_active();
        let Some(address) = enabled
            .then(|| self.server_address())
            .flatten()
            .map(str::to_owned)
        else {
            self.vr_relay.stop();
            return;
        };
        let Some(own_uuid) = self.vr_relay_profile() else {
            self.vr_relay.stop();
            return;
        };

        if self
            .vr_relay
            .session
            .as_ref()
            .is_some_and(|s| s.address != address || s.uuid != own_uuid)
        {
            self.vr_relay.stop();
        }
        if self.vr_relay.session.is_none()
            && Instant::now() >= self.vr_relay.retry_at
            && !self.vr_relay.connect(&address, own_uuid)
        {
            self.vr_relay.retry_at = Instant::now() + RETRY_AFTER;
        }

        let now = Instant::now();
        let mut closed = false;
        if let Some(session) = &self.vr_relay.session {
            while let Ok(event) = session.events.try_recv() {
                match event {
                    Event::Pose(uuid, rot) if self.vr_relay_player_allowed(uuid) => {
                        self.vr_relay
                            .players
                            .insert(uuid, RelayPlayer { rot, seen: now });
                    }
                    Event::Leave(uuid) => {
                        self.vr_relay.players.remove(&uuid);
                    }
                    Event::Closed => closed = true,
                    Event::Pose(_, _) => {}
                }
            }
        }
        self.vr_relay
            .players
            .retain(|_, p| now.duration_since(p.seen) <= STALE_AFTER);
        if closed {
            self.vr_relay.stop();
            self.vr_relay.retry_at = now + RETRY_AFTER;
            return;
        }

        if self
            .vr_relay
            .last_send
            .is_none_or(|last| now.duration_since(last) >= SEND_EVERY)
            && let Some(local) = self.vr_local_pose()
        {
            let height = (self.vivecraft.user_height.unwrap_or(1.52) / 1.52).clamp(0.5, 1.5);
            let packet = encode_pose(own_uuid, &local, xr_headset::world_scale(), height);
            if let Some(session) = &self.vr_relay.session {
                // Dropping an old frame is preferable to blocking the 20 Hz game tick.
                let _ = session.commands.try_send(Command::Pose(packet));
            }
            self.vr_relay.last_send = Some(now);
        }
    }
}

fn room_name(address: &str) -> String {
    let hash = Sha256::digest(address.to_lowercase().as_bytes());
    format!(
        "mc-{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash)
    )
}

fn uuid_string(uuid: u128) -> String {
    let h = format!("{uuid:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

fn relay_thread(
    room: &str,
    uuid: u128,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<Event>,
    cancel: Arc<AtomicBool>,
) {
    let url = format!("{ENDPOINT}?room={room}");
    let result = (|| -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (mut socket, _) = tungstenite::connect(&url)?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        set_read_timeout(socket.get_mut(), Some(Duration::from_millis(10)))?;
        let hello = serde_json::json!({
            "type": "hello",
            "protocol": 2,
            "room": room,
            "uuid": uuid_string(uuid),
        });
        socket.send(tungstenite::Message::Text(hello.to_string().into()))?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = socket.close(None);
                return Ok(());
            }
            while let Ok(command) = commands.try_recv() {
                match command {
                    Command::Pose(bytes) => {
                        socket.send(tungstenite::Message::Binary(bytes.into()))?
                    }
                    Command::Stop => {
                        let _ = socket.close(None);
                        return Ok(());
                    }
                }
            }
            match socket.read() {
                Ok(tungstenite::Message::Binary(bytes)) => {
                    if let Some((uuid, rot)) = decode_pose(&bytes) {
                        let _ = events.send(Event::Pose(uuid, rot));
                    }
                }
                Ok(tungstenite::Message::Text(text)) => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
                        && v.get("type").and_then(|v| v.as_str()) == Some("leave")
                        && let Some(uuid) =
                            v.get("uuid").and_then(|v| v.as_str()).and_then(parse_uuid)
                    {
                        let _ = events.send(Event::Leave(uuid));
                    }
                }
                Ok(tungstenite::Message::Ping(p)) => socket.send(tungstenite::Message::Pong(p))?,
                Ok(tungstenite::Message::Close(_)) => return Ok(()),
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
                _ => {}
            }
        }
    })();
    if let Err(e) = result {
        log::debug!("VR pose relay disconnected: {e}");
    }
    let _ = events.send(Event::Closed);
}

fn set_read_timeout(
    stream: &mut tungstenite::stream::MaybeTlsStream<std::net::TcpStream>,
    timeout: Option<Duration>,
) -> std::io::Result<()> {
    match stream {
        tungstenite::stream::MaybeTlsStream::Plain(s) => s.set_read_timeout(timeout),
        tungstenite::stream::MaybeTlsStream::Rustls(s) => s.get_ref().set_read_timeout(timeout),
        _ => Ok(()),
    }
}

fn encode_pose(
    uuid: u128,
    local: &super::vivecraft_net::LocalPose,
    world: f32,
    height: f32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(117);
    out.extend_from_slice(&MAGIC.to_be_bytes());
    out.extend_from_slice(&[PACKET_VERSION, POSE_PACKET]);
    out.extend_from_slice(&uuid.to_be_bytes());
    out.extend_from_slice(&world.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.push(u8::from(local.seated) | (u8::from(local.left_handed) << 1));
    out.extend_from_slice(&7u16.to_be_bytes());
    for pose in [&local.hmd, &local.main, &local.off] {
        for value in [pose.position.x, pose.position.y, pose.position.z] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        for value in [
            pose.orientation.w,
            pose.orientation.x,
            pose.orientation.y,
            pose.orientation.z,
        ] {
            out.extend_from_slice(&value.to_be_bytes());
        }
    }
    out
}

fn decode_pose(bytes: &[u8]) -> Option<(u128, RotInfo)> {
    if bytes.len() < 117
        || u32::from_be_bytes(bytes[0..4].try_into().ok()?) != MAGIC
        || bytes[4] != PACKET_VERSION
        || bytes[5] != POSE_PACKET
    {
        return None;
    }
    let uuid = u128::from_be_bytes(bytes[6..22].try_into().ok()?);
    let world_scale = read_f32(bytes, 22)?;
    let height_scale = read_f32(bytes, 26)?;
    let flags = bytes[30];
    let mask = u16::from_be_bytes(bytes[31..33].try_into().ok()?);
    if mask & 7 != 7
        || mask & !0x03ff != 0
        || bytes.len() != 33 + mask.count_ones() as usize * 28
        || !(0.1..=10.0).contains(&world_scale)
        || !(0.5..=1.5).contains(&height_scale)
    {
        return None;
    }
    let mut offset = 33;
    let mut mandatory = Vec::with_capacity(3);
    for bit in 0..10 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let pose = read_pose(bytes, offset)?;
        if bit < 3 {
            mandatory.push(pose);
        }
        offset += 28;
    }
    let [hmd, main, off]: [Pose; 3] = mandatory.try_into().ok()?;
    Some((
        uuid,
        RotInfo {
            seated: flags & 1 != 0,
            left_handed: flags & 2 != 0,
            head_pos: hmd.position,
            head_quat: hmd.orientation,
            main_hand_pos: main.position,
            main_hand_quat: main.orientation,
            off_hand_pos: off.position,
            off_hand_quat: off.orientation,
            world_scale,
            height_scale: if flags & 1 != 0 { 1.0 } else { height_scale },
            head_yaw_body: false,
            gun_angle: None,
        },
    ))
}

fn read_f32(bytes: &[u8], at: usize) -> Option<f32> {
    let value = f32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
    value.is_finite().then_some(value)
}

fn read_pose(bytes: &[u8], at: usize) -> Option<Pose> {
    let position = Vec3::new(
        read_f32(bytes, at)?,
        read_f32(bytes, at + 4)?,
        read_f32(bytes, at + 8)?,
    );
    if position.length_squared() > 256.0 {
        return None;
    }
    let q = Quat::from_xyzw(
        read_f32(bytes, at + 16)?,
        read_f32(bytes, at + 20)?,
        read_f32(bytes, at + 24)?,
        read_f32(bytes, at + 12)?,
    );
    let len = q.length();
    if !(0.5..=1.5).contains(&len) {
        return None;
    }
    Some(Pose {
        position,
        orientation: q.normalize(),
    })
}

fn parse_uuid(text: &str) -> Option<u128> {
    u128::from_str_radix(&text.replace('-', ""), 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> super::super::vivecraft_net::LocalPose {
        super::super::vivecraft_net::LocalPose {
            hmd: Pose {
                position: Vec3::new(0.0, 1.6, 0.0),
                orientation: Quat::IDENTITY,
            },
            main: Pose {
                position: Vec3::new(-0.3, 1.2, -0.4),
                orientation: Quat::from_rotation_y(0.2),
            },
            off: Pose {
                position: Vec3::new(0.3, 1.2, -0.4),
                orientation: Quat::from_rotation_x(-0.1),
            },
            left_handed: true,
            seated: false,
        }
    }

    #[test]
    fn arms_packet_round_trips() {
        let uuid = 0x00112233445566778899aabbccddeeff;
        let packet = encode_pose(uuid, &local(), 1.0, 1.1);
        assert_eq!(packet.len(), 117);
        let (got_uuid, rot) = decode_pose(&packet).unwrap();
        assert_eq!(got_uuid, uuid);
        assert!(rot.left_handed);
        assert!(rot.off_hand_pos.abs_diff_eq(local().off.position, 1e-6));
        assert!(
            rot.main_hand_quat
                .abs_diff_eq(local().main.orientation, 1e-6)
        );
    }

    #[test]
    fn rejects_non_finite_and_impossible_pose() {
        let mut packet = encode_pose(1, &local(), 1.0, 1.0);
        packet[33..37].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(decode_pose(&packet).is_none());
        let mut packet = encode_pose(1, &local(), 1.0, 1.0);
        packet[33..37].copy_from_slice(&100.0f32.to_be_bytes());
        assert!(decode_pose(&packet).is_none());
    }

    #[test]
    fn every_truncation_and_invalid_header_is_rejected_without_panicking() {
        let packet = encode_pose(1, &local(), 1.0, 1.0);
        for len in 0..packet.len() {
            assert!(
                decode_pose(&packet[..len]).is_none(),
                "accepted {len} bytes"
            );
        }
        for (at, value) in [(0, 0), (4, 2), (5, 9)] {
            let mut bad = packet.clone();
            bad[at] = value;
            assert!(decode_pose(&bad).is_none());
        }
        let mut bad_mask = packet;
        bad_mask[31..33].copy_from_slice(&0x8007u16.to_be_bytes());
        assert!(decode_pose(&bad_mask).is_none());
    }

    #[test]
    fn optional_full_body_poses_are_skipped_but_size_must_match_the_mask() {
        let mut packet = encode_pose(7, &local(), 1.0, 1.0);
        packet[31..33].copy_from_slice(&0x000fu16.to_be_bytes());
        // One optional waist pose, in the same seven-float wire representation.
        packet.extend_from_slice(&[0; 28]);
        packet[117 + 12..117 + 16].copy_from_slice(&1.0f32.to_be_bytes());
        assert_eq!(decode_pose(&packet).unwrap().0, 7);
        packet.push(0);
        assert!(decode_pose(&packet).is_none());
    }

    #[test]
    fn bad_scales_and_quaternions_are_rejected() {
        for (at, value) in [(22, 0.0f32), (22, 10.1), (26, 0.49), (26, 1.51)] {
            let mut packet = encode_pose(1, &local(), 1.0, 1.0);
            packet[at..at + 4].copy_from_slice(&value.to_be_bytes());
            assert!(decode_pose(&packet).is_none());
        }
        let mut zero_quat = encode_pose(1, &local(), 1.0, 1.0);
        zero_quat[45..61].fill(0);
        assert!(decode_pose(&zero_quat).is_none());
    }

    #[test]
    fn room_is_case_insensitive_and_uuid_is_standard() {
        assert_eq!(
            room_name("Example.COM:25565"),
            room_name("example.com:25565")
        );
        assert_eq!(
            uuid_string(0x00112233445566778899aabbccddeeff),
            "00112233-4455-6677-8899-aabbccddeeff"
        );
    }
}
