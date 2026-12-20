//! The `/health` endpoint and the `healthcheck` subcommand that calls it.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;

use crate::db::Db;

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize)]
pub struct Health {
    status: &'static str,
}

pub async fn health(State(db): State<Db>) -> (StatusCode, Json<Health>) {
    let problem = match db.is_healthy().await {
        Ok(true) => return (StatusCode::OK, Json(Health { status: "ok" })),
        Ok(false) => "the database has an unexpected schema version".to_owned(),
        Err(error) => error.to_string(),
    };
    tracing::error!("health check failed: {problem}");
    let body = Health {
        status: "unavailable",
    };
    (StatusCode::SERVICE_UNAVAILABLE, Json(body))
}

/// Asks the server running on this machine whether it is healthy.
pub fn check(listen: SocketAddr) -> io::Result<()> {
    let mut stream = TcpStream::connect_timeout(&reachable(listen), TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    stream.take(64 * 1024).read_to_string(&mut response)?;
    if response.starts_with("HTTP/1.1 200 ") {
        Ok(())
    } else {
        let status = response.lines().next().unwrap_or("no response");
        Err(io::Error::other(format!(
            "the server is not healthy: {status}"
        )))
    }
}

/// `0.0.0.0` and `::` mean every interface and are not an address to connect to.
fn reachable(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reports_a_database_problem() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("test.db")).unwrap();
        assert_eq!(health(State(db.clone())).await.0, StatusCode::OK);

        db.write(|c| c.pragma_update(None, "user_version", 999))
            .await
            .unwrap();
        let status = health(State(db)).await.0;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}
