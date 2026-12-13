use std::time::Duration;

/// How the client frames commands and collects replies.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum RconMode {
    /// Follows the Valve Source RCON spec: packets up to 4096 bytes, command bodies
    /// up to 511 bytes (longer commands are split), replies may span several packets
    /// and are collected until `idle_timeout` passes with no new packet.
    #[default]
    Standard,

    /// Matches how Factorio's RCON server behaves:
    /// - every command is sent as one packet, up to [`FACTORIO_MAX_PACKET_SIZE`];
    ///   a larger command fails with an error instead of being split,
    /// - the reply is the first packet carrying the command's id, with no idle wait,
    ///   and may be up to [`FACTORIO_MAX_PACKET_SIZE`],
    /// - a command is never resent automatically. A failed command returns its error;
    ///   with `auto_reconnect` the connection is re-established for the next call.
    Factorio,
}

/// Largest packet accepted or sent in [`RconMode::Factorio`] (16 MiB).
/// Factorio 2.1 was measured accepting a 2 MB command and sending a 1 MB reply in one packet.
pub const FACTORIO_MAX_PACKET_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RconClientConfig {
    pub address: String,
    pub port: u16,
    pub password: String,
    pub io_timeout: Duration,
    pub idle_timeout: Duration,
    pub auto_reconnect: bool,
    pub max_reconnect_attempts: usize,
    pub mode: RconMode,
}

const DEFAULT_IO_TIMOUT: Duration = Duration::from_secs(5);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_RECONNECT_ATTEMPTS: usize = 3;

impl Default for RconClientConfig {
    fn default() -> Self {
        Self {
            address: String::new(),
            port: 0,
            password: String::new(),
            io_timeout: DEFAULT_IO_TIMOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            auto_reconnect: false,
            max_reconnect_attempts: MAX_RECONNECT_ATTEMPTS,
            mode: RconMode::Standard,
        }
    }
}

impl RconClientConfig {
    pub fn new(address: String, port: u16, password: String) -> Self {
        Self {
            address,
            port,
            password,
            ..Default::default()
        }
    }

    /// A config for a Factorio server: [`RconMode::Factorio`] with the default timeouts.
    pub fn factorio(address: String, port: u16, password: String) -> Self {
        Self::new(address, port, password).mode(RconMode::Factorio)
    }

    /// Some servers split responses into multiple packets,
    /// This controls how long the client will wait for additional packets after receiving a response
    /// before returning the response to the caller.
    ///
    /// Setting this too low may cause incomplete responses,
    /// while setting it too high may cause increased latency.
    ///
    /// Not used in [`RconMode::Factorio`], which returns on the first reply packet.
    pub fn idle_timeout(mut self, t: Duration) -> Self { self.idle_timeout = t; self }

    /// How long the client will wait for a response from the server before timing out and returning an error.
    pub fn io_timeout(mut self, t: Duration) -> Self { self.io_timeout = t; self }

    /// Whether the client should attempt to automatically reconnect and re-authenticate
    /// if the connection is lost while executing a command.
    ///
    /// In [`RconMode::Standard`] the command is then resent. In [`RconMode::Factorio`] it is not:
    /// the error is returned and the fresh connection is used by the next call.
    pub fn auto_reconnect(mut self, v: bool) -> Self { self.auto_reconnect = v; self }

    /// The maximum number of times the client will attempt to reconnect and re-authenticate
    pub fn max_reconnect_attempts(mut self, v: usize) -> Self { self.max_reconnect_attempts = v; self }

    /// Selects how commands are framed and replies collected. See [`RconMode`].
    pub fn mode(mut self, mode: RconMode) -> Self { self.mode = mode; self }

    pub(crate) fn limits(&self) -> PacketLimits {
        match self.mode {
            RconMode::Standard => PacketLimits::STANDARD,
            RconMode::Factorio => PacketLimits::FACTORIO,
        }
    }
}

/// Size limits applied when building and reading packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PacketLimits {
    /// Largest command body that will be written.
    pub max_body: usize,
    /// Largest value of a packet's size field (id + type + body + 2 terminators).
    pub max_payload: usize,
}

impl PacketLimits {
    pub const STANDARD: PacketLimits = PacketLimits { max_body: 511, max_payload: 4096 };
    pub const FACTORIO: PacketLimits = PacketLimits {
        max_body: FACTORIO_MAX_PACKET_SIZE,
        max_payload: FACTORIO_MAX_PACKET_SIZE,
    };
}
