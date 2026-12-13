use tokio::{io::{AsyncRead, AsyncWrite}, net::TcpStream, time::timeout};

use crate::{client::RconClient, client_config::RconMode, common::PacketType, errors::RconError};


impl RconClient<TcpStream> {
    /// Sends `command` and returns the server's reply.
    ///
    /// Behaviour depends on [`RconMode`]; see its docs. In short, `Standard` splits long
    /// commands, gathers multi-packet replies and resends on failure, while `Factorio`
    /// sends one packet, returns the first matching reply and never resends.
    pub async fn execute(&mut self, command: &str) -> Result<String, RconError> {
        match self.client_config.mode {
            RconMode::Standard => self.execute_standard(command).await,
            RconMode::Factorio => self.execute_factorio(command).await,
        }
    }

    async fn execute_factorio(&mut self, command: &str) -> Result<String, RconError> {
        if self.broken {
            if !self.client_config.auto_reconnect {
                return Err(RconError::ClientError(
                    "connection is unusable after an earlier failure; reconnect the client".to_string()
                ));
            }
            log::warn!("Reconnecting before command: the previous command left the connection unusable");
            self.reconnect().await?;
        }

        // Refuse an oversized command before anything is written, leaving the connection usable.
        let limits = self.client_config.limits();
        if command.len() > limits.max_body || command.len() + 10 > limits.max_payload {
            return Err(RconError::Protocol(format!(
                "[WRITE] command is {} bytes, over the {} byte limit; it was not sent",
                command.len(), limits.max_payload - 10
            )));
        }

        match self.execute_single(command).await {
            Ok(out) => Ok(out),
            Err(e) => {
                // A timeout or I/O error can leave half a packet on the wire, so the
                // stream can't be trusted any more. Never resend: the command may already
                // have run on the server.
                if matches!(e, RconError::Timeout | RconError::Io(_) | RconError::Protocol(_) | RconError::Utf8(_)) {
                    self.broken = true;
                    if self.client_config.auto_reconnect {
                        if let Err(re) = self.reconnect().await {
                            log::warn!("Reconnect after failed command also failed: {:?}", re);
                        }
                    }
                }
                Err(e)
            }
        }
    }

    async fn reconnect(&mut self) -> Result<(), RconError> {
        *self = RconClient::connect(self.client_config.clone()).await?;
        Ok(())
    }

    async fn execute_standard(&mut self, command: &str) -> Result<String, RconError> {
        const MAX_BODY_SIZE: usize = 511;
        
        if command.len() <= MAX_BODY_SIZE {
            return self.execute_with_retry(command).await;
        }

        log::warn!("Command exceeds {} bytes ({}), splitting into {} chunks", 
            MAX_BODY_SIZE, command.len(), (command.len() + MAX_BODY_SIZE - 1) / MAX_BODY_SIZE);

        let chunks: Vec<&str> = command
            .as_bytes()
            .chunks(MAX_BODY_SIZE)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
            .collect();

        let mut results = Vec::new();
        for chunk in chunks {
            results.push(self.execute_with_retry(chunk).await?);
        }
        Ok(results.join(""))
    }

    async fn execute_with_retry(&mut self, command: &str) -> Result<String, RconError> {
        for attempt in 0..self.client_config.max_reconnect_attempts {
            log::debug!("Executing command with attempt {}/{}", attempt + 1, self.client_config.max_reconnect_attempts);
            match self._execute(command).await {
                Ok(result) => return Ok(result),
                Err(e) => log::warn!("Failed to execute command on attempt {}/{}. Error: {:?}", attempt + 1, self.client_config.max_reconnect_attempts, e),
            }

            if self.client_config.auto_reconnect && attempt < self.client_config.max_reconnect_attempts {
                log::warn!("Attempting to reconnect client and retry command execution");
                *self = RconClient::connect(self.client_config.clone()).await?;
            } else {
                break;
            }
        }

        Err(RconError::ClientError(format!("Failed to execute command after {} attempts", self.client_config.max_reconnect_attempts)))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> RconClient<S> {
    /// Factorio-style exchange: one packet out, and the first packet back with the
    /// same id is the whole reply. Waits at most `io_timeout` for it.
    pub(crate) async fn execute_single(&mut self, command: &str) -> Result<String, RconError> {
        log::debug!("Executing command ({} bytes)", command.len());
        let cmd_id = self.write_packet(PacketType::ServerDataExecCommand, command).await?;

        let deadline = tokio::time::Instant::now() + self.client_config.io_timeout;
        loop {
            let pkt = match tokio::time::timeout_at(deadline, self.read_packet()).await {
                Ok(res) => res?,
                Err(_) => return Err(RconError::Timeout),
            };
            if pkt.id != cmd_id {
                log::debug!("Ignoring packet with id {:?} while waiting for id {:?}", pkt.id, cmd_id);
                continue;
            }
            return Ok(pkt.body);
        }
    }

    async fn _execute(&mut self, command: &str) -> Result<String, RconError> {
        log::debug!("Executing command: {:?}", command);
        let cmd_id = self.write_packet(PacketType::ServerDataExecCommand, command).await?;

        let mut out = String::new();
        let mut data_seen = false;

        loop {
            // Wait up to io_timeout for the first packet, then idle_timeout for each further one.
            let wait = if data_seen { self.client_config.idle_timeout } else { self.client_config.io_timeout };
            match timeout(wait, self.read_packet()).await {
                Ok(Ok(pkt)) => {
                    if pkt.id != cmd_id {
                        log::debug!("Received packet with id {:?} while waiting for response to command with id {:?}, ignoring", pkt.id, cmd_id);
                        continue;
                    }

                    data_seen = true;
                    let ptype: i32 = pkt.packet_type.into();
                    match ptype {
                        0 => out.push_str(&pkt.body),
                        2 => out.push_str(&pkt.body),
                        _ => log::debug!(
                            "Received packet with unexpected type {:?} while waiting for command response, ignoring", 
                            pkt.packet_type
                        )
                    }
                },
                Ok(Err(RconError::Timeout)) | Err(_) if data_seen => {
                    log::debug!("Idle timeout reached while waiting for more data, returning response");
                    break;
                },
                Ok(Err(e)) => {
                    return Err(e)
                },
                Err(_) => {
                    return Err(RconError::Timeout);
                }
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::{RconClientConfig, RconMode};

    use super::*;
    use tokio::io::duplex;

    const MAX_BUFFER_SIZE: usize = 4096;

    #[tokio::test]
    async fn exec_aggregates_multiple_packets_then_stops_on_idle() {
        const TIMEOUT: Duration = Duration::from_millis(100);
        const EXPECTED_ID: i32 = 1;

        let (client_stream, server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(RconClientConfig {
                idle_timeout: TIMEOUT,
                io_timeout: Duration::from_secs(1),
                ..Default::default()
            });

        let server = tokio::spawn(async move {
            let mut server_client = RconClient::new(server_stream)
                .with_client_config(RconClientConfig {
                    io_timeout: Duration::from_secs(1),
                    ..Default::default()
                });
            
            let cmd = server_client.read_packet().await.unwrap();
            assert_eq!(cmd.packet_type, PacketType::ServerDataExecCommand);
            assert_eq!(cmd.body, "cmd");

            server_client = server_client.with_next_id(EXPECTED_ID);
            server_client.write_packet(PacketType::ServerDataExecCommand, "hello ").await.unwrap();
            server_client = server_client.with_next_id(EXPECTED_ID);
            server_client.write_packet(PacketType::ServerDataExecCommand, "world").await.unwrap();
            tokio::time::sleep(TIMEOUT * 2).await;
        });

        let out = client._execute("cmd").await.unwrap();
        assert_eq!(out, "hello world");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn exec_ignores_unrelated_packet_ids() {
        const TIMEOUT: Duration = Duration::from_millis(100);
        const EXPECTED_ID: i32 = 1;
        const UNRELATED_ID: i32 = 2;

        let (client_stream, server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(RconClientConfig {
                idle_timeout: TIMEOUT,
                io_timeout: Duration::from_secs(1),
                ..Default::default()
            });

        let server = tokio::spawn(async move {
            let mut server_client = RconClient::new(server_stream)
                .with_client_config(RconClientConfig {
                    io_timeout: Duration::from_secs(1),
                    ..Default::default()
                });
            
            let cmd = server_client.read_packet().await.unwrap();
            assert_eq!(cmd.packet_type, PacketType::ServerDataExecCommand);
            assert_eq!(cmd.body, "cmd");

            server_client = server_client.with_next_id(UNRELATED_ID);
            server_client.write_packet(PacketType::ServerDataExecCommand, "unrelated").await.unwrap();
            server_client = server_client.with_next_id(EXPECTED_ID);
            server_client.write_packet(PacketType::ServerDataExecCommand, "hello world").await.unwrap();
            tokio::time::sleep(TIMEOUT * 2).await;
        });

        let out = client._execute("cmd").await.unwrap();
        assert_eq!(out, "hello world");
        server.await.unwrap();
    }

    fn factorio_config(io_timeout: Duration) -> RconClientConfig {
        RconClientConfig { io_timeout, ..Default::default() }.mode(RconMode::Factorio)
    }

    #[tokio::test]
    async fn factorio_returns_first_matching_packet_without_idle_wait() {
        let (client_stream, server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(factorio_config(Duration::from_secs(5)).idle_timeout(Duration::from_secs(30)));

        let server = tokio::spawn(async move {
            let mut server_client = RconClient::new(server_stream);
            let cmd = server_client.read_packet().await.unwrap();
            server_client = server_client.with_next_id(cmd.id + 100);
            server_client.write_packet(PacketType::ServerDataResponseValue, "unrelated").await.unwrap();
            server_client = server_client.with_next_id(cmd.id);
            server_client.write_packet(PacketType::ServerDataResponseValue, "reply").await.unwrap();
            // Keep the stream open so only an idle wait could delay the client.
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let started = std::time::Instant::now();
        let out = client.execute_single("cmd").await.unwrap();
        assert_eq!(out, "reply");
        assert!(started.elapsed() < Duration::from_millis(500), "took {:?}", started.elapsed());
        server.abort();
    }

    #[tokio::test]
    async fn factorio_sends_large_command_as_one_packet_and_reads_large_reply() {
        let (client_stream, server_stream) = duplex(64 * 1024);
        let mut client = RconClient::new(client_stream)
            .with_client_config(factorio_config(Duration::from_secs(5)));
        let command = format!("/sc rcon.print([=[{}]=])", "c".repeat(2 * 1024 * 1024));
        let expected_len = command.len();

        let server = tokio::spawn(async move {
            let mut server_client = RconClient::new(server_stream)
                .with_client_config(factorio_config(Duration::from_secs(5)));
            let cmd = server_client.read_packet().await.unwrap();
            assert_eq!(cmd.body.len(), expected_len);
            server_client = server_client.with_next_id(cmd.id);
            server_client.write_packet(PacketType::ServerDataResponseValue, &"r".repeat(1024 * 1024)).await.unwrap();
        });

        let out = client.execute_single(&command).await.unwrap();
        assert_eq!(out.len(), 1024 * 1024);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn factorio_times_out_instead_of_returning_empty() {
        let (client_stream, _server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(factorio_config(Duration::from_millis(100)));
        let err = client.execute_single("cmd").await.unwrap_err();
        assert!(matches!(err, RconError::Timeout), "{err:?}");
    }

    #[tokio::test]
    async fn standard_waits_io_timeout_for_first_packet() {
        let (client_stream, server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(RconClientConfig {
                idle_timeout: Duration::from_millis(50),
                io_timeout: Duration::from_secs(2),
                ..Default::default()
            });

        let server = tokio::spawn(async move {
            let mut server_client = RconClient::new(server_stream);
            let cmd = server_client.read_packet().await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            server_client = server_client.with_next_id(cmd.id);
            server_client.write_packet(PacketType::ServerDataResponseValue, "slow").await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let out = client._execute("cmd").await.unwrap();
        assert_eq!(out, "slow");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn standard_errors_when_no_reply_arrives() {
        let (client_stream, _server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(RconClientConfig {
                idle_timeout: Duration::from_millis(20),
                io_timeout: Duration::from_millis(100),
                ..Default::default()
            });
        let err = client._execute("cmd").await.unwrap_err();
        assert!(matches!(err, RconError::Timeout), "{err:?}");
    }

    #[tokio::test]
    async fn standard_idle_longer_than_io_timeout_still_returns_reply() {
        // iron used idle 30 s with io 5 s; the reply must still come back.
        let (client_stream, server_stream) = duplex(MAX_BUFFER_SIZE);
        let mut client = RconClient::new(client_stream)
            .with_client_config(RconClientConfig {
                idle_timeout: Duration::from_secs(30),
                io_timeout: Duration::from_millis(200),
                ..Default::default()
            });

        let server = tokio::spawn(async move {
            let mut server_client = RconClient::new(server_stream);
            let cmd = server_client.read_packet().await.unwrap();
            server_client = server_client.with_next_id(cmd.id);
            server_client.write_packet(PacketType::ServerDataResponseValue, "ok").await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });

        let out = client._execute("cmd").await.unwrap();
        assert_eq!(out, "ok");
        server.abort();
    }

    mod tcp {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use tokio::net::{TcpListener, TcpStream};
        use super::*;

        /// A Factorio-like server: accepts any password, replies "done:<body>" in one
        /// packet. Replies to bodies starting with "slow" only after `slow_delay`.
        async fn spawn_server(slow_delay: Duration) -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let commands = Arc::new(AtomicUsize::new(0));
            let connections = Arc::new(AtomicUsize::new(0));
            let (c, n) = (commands.clone(), connections.clone());
            tokio::spawn(async move {
                loop {
                    let (sock, _) = listener.accept().await.unwrap();
                    n.fetch_add(1, Ordering::SeqCst);
                    let c = c.clone();
                    tokio::spawn(async move {
                        let mut srv = RconClient::new(sock)
                            .with_client_config(RconClientConfig { io_timeout: Duration::from_secs(60), ..Default::default() }.mode(RconMode::Factorio));
                        let auth = srv.read_packet().await.unwrap();
                        srv = srv.with_next_id(auth.id);
                        srv.write_packet(PacketType::ServerDataAuthResponse, "").await.unwrap();
                        while let Ok(cmd) = srv.read_packet().await {
                            c.fetch_add(1, Ordering::SeqCst);
                            if cmd.body.starts_with("slow") {
                                tokio::time::sleep(slow_delay).await;
                            }
                            srv = srv.with_next_id(cmd.id);
                            if srv.write_packet(PacketType::ServerDataResponseValue, &format!("done:{}", cmd.body)).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            (port, commands, connections)
        }

        fn config(port: u16, auto_reconnect: bool) -> RconClientConfig {
            RconClientConfig::factorio("127.0.0.1".to_string(), port, "pw".to_string())
                .io_timeout(Duration::from_millis(200))
                .auto_reconnect(auto_reconnect)
        }

        #[tokio::test]
        async fn factorio_mode_never_resends_and_reconnects_for_next_call() {
            let (port, commands, connections) = spawn_server(Duration::from_millis(600)).await;
            let mut client: RconClient<TcpStream> = RconClient::connect(config(port, true)).await.unwrap();

            let err = client.execute("slow command").await.unwrap_err();
            assert!(matches!(err, RconError::Timeout), "{err:?}");
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert_eq!(commands.load(Ordering::SeqCst), 1, "command must be sent exactly once");

            let out = client.execute("next").await.unwrap();
            assert_eq!(out, "done:next");
            assert_eq!(connections.load(Ordering::SeqCst), 2);
        }

        #[tokio::test]
        async fn factorio_mode_without_reconnect_refuses_broken_connection() {
            let (port, commands, _) = spawn_server(Duration::from_millis(600)).await;
            let mut client: RconClient<TcpStream> = RconClient::connect(config(port, false)).await.unwrap();

            assert!(client.execute("slow command").await.is_err());
            let err = client.execute("next").await.unwrap_err();
            assert!(matches!(err, RconError::ClientError(_)), "{err:?}");
            assert_eq!(commands.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn factorio_mode_rejects_command_over_cap_without_sending() {
            let (port, commands, connections) = spawn_server(Duration::ZERO).await;
            let mut client: RconClient<TcpStream> = RconClient::connect(config(port, true)).await.unwrap();

            let huge = "a".repeat(crate::FACTORIO_MAX_PACKET_SIZE);
            let err = client.execute(&huge).await.unwrap_err();
            assert!(matches!(err, RconError::Protocol(_)), "{err:?}");
            assert_eq!(client.execute("ok").await.unwrap(), "done:ok");
            assert_eq!(commands.load(Ordering::SeqCst), 1);
            assert_eq!(connections.load(Ordering::SeqCst), 1, "an oversized command must not cost a reconnect");
        }
    }
}