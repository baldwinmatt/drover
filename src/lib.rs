//! Drover hub: durable state, a Herdr observer, a Unix-socket daemon and a
//! loopback HTTP service that talks to the daemon over that socket.

pub mod artifacts;
pub mod daemon;
pub mod github;
pub mod herdr;
pub mod history;
pub mod host;
pub mod http;
pub mod ledger;
pub mod mcp;
pub mod provenance;
pub mod spoke;
pub mod state;
pub mod verify;
pub mod workflow;

/// Random lowercase-hex string of `bytes` random bytes.
pub fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub mod remote_mcp;

pub mod planning;

pub mod doctor;
pub mod recovery;
