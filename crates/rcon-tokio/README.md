# Overview

RCON protocol implementation. 

## Installation

```
cargo add rcon-tokio
```

or add the following line to your Cargo.toml

```
rcon-tokio = "0.2"
```

## QuickStart

```rust
use rcon_tokio::{RconClient, RconClientConfig, errors::RconError};

let rcon_client_config = RconClientConfig::new(
    "my_server_host",
    "my_server_port",
    "my_server_password",
)
// Some servers split responses. This is how long to wait between responses for the next
// Values above 200 ms not recommended.
.idle_timeout(Duration::from_millis(123)) 
// How long to wait before timing out a request.
// This is distinct from idle_timeout, in that it causes an error.
.io_timeout(Duration::from_millis(123))
// Maximum times to attempt server reconnect on failed command
.max_reconnect_attempts(3)
// Reconnect to server on failed command?
.auto_reconnect(true);

let mut client = RconClient::connect(rcon_client_config).await?;
client.execute("myCommand").await?;
```

## Factorio mode

Factorio's RCON server does not follow the Valve spec: it sends each reply as a single
packet that can be far larger than 4096 bytes, accepts command packets far larger than
511 bytes, and ignores the spec's end-of-reply probe. Use `RconMode::Factorio` for it:

```rust
use rcon_tokio::{RconClient, RconClientConfig};

let config = RconClientConfig::factorio("127.0.0.1".into(), 27015, "password".into())
    .io_timeout(Duration::from_secs(10)) // longest a single command may take
    .auto_reconnect(true);               // reconnect after a failure, for the next call

let mut client = RconClient::connect(config).await?;
let reply = client.execute("/sc rcon.print(game.tick)").await?;
```

In this mode the client:

- sends every command as one packet, up to 16 MiB (`FACTORIO_MAX_PACKET_SIZE`), and returns
  an error without sending anything if the command is larger. It never splits a command.
- returns as soon as the first packet with the command's id arrives, with no idle wait
  (`idle_timeout` is unused), and accepts replies up to 16 MiB.
- returns `RconError::Timeout` if no reply arrives within `io_timeout`, never an empty string.
- never resends a command. If a command fails with a timeout or I/O error, the error is
  returned; with `auto_reconnect` the connection is re-established so the next call works,
  and without it later calls fail until you reconnect.

Measured on Factorio 2.1.25: a 2 MB command was accepted in one packet and a 1 MB reply came
back in one packet.

In the default `RconMode::Standard`, the first reply packet is now awaited for up to
`io_timeout` (it used to give up after `idle_timeout` and return `""`), and a missing reply
is an `RconError::Timeout`.

## Contributions

This RCON client was developed with Factorio / MacOS in mind. 

If you notice any issues, please raise an issue here: https://github.com/connor-hanson/rcon-rs
