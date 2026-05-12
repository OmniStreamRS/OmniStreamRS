use anyhow::anyhow;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::Instrument;

pub(crate) async fn perform_handshake(socket: &mut TcpStream) -> anyhow::Result<()> {
    let handshake_span =
        tracing::debug_span!("rtmp_handshake", peer_addr = ?socket.peer_addr().ok());
    async {
        let start = Instant::now();
        tracing::debug!("Starting RTMP handshake");

        // 1. 读取 C0 + C1 (共 1537 字节)
        let mut c0c1 = [0u8; 1537];
        socket.read_exact(&mut c0c1).await?;
        let version = c0c1[0];
        tracing::debug!(version, "Received C0C1, first byte (version)");

        if version != 3 {
            tracing::warn!(version, "Unsupported RTMP version");
            return Err(anyhow!("unsupported RTMP version {}", version));
        }
        tracing::debug!(version, "RTMP version supported");

        // 可选：记录 C1 的前 8 字节（时间戳 + 零？）
        let c1_timestamp = u32::from_be_bytes(c0c1[1..5].try_into().unwrap());
        tracing::debug!(c1_timestamp, "C1 timestamp");

        // 2. 构建 S0 + S1
        let mut s0s1 = vec![0u8; 1537];
        s0s1[0] = 3; // S0 version
        let s1_timestamp = chrono::Utc::now().timestamp_millis() as u32;
        s0s1[1..5].copy_from_slice(&s1_timestamp.to_be_bytes());
        // S1 的剩余部分（5..1537）已经为零，符合 RTMP 规范要求
        tracing::debug!(s1_timestamp, "Built S0S1");

        // 3. 发送 S0S1，然后回显 C0C1[1..] 作为 S2 的先行数据（实际 S2 稍后由客户端发来）
        socket.write_all(&s0s1).await?;
        socket.write_all(&c0c1[1..]).await?;
        socket.flush().await?;
        tracing::debug!("Sent S0S1 and echoed C1 payload (as part of S2 expectation)");

        // 4. 读取 C2（1536 字节）
        let mut c2 = [0u8; 1536];
        socket.read_exact(&mut c2).await?;
        tracing::debug!("Received C2");

        let elapsed = start.elapsed();
        tracing::debug!(
            elapsed_ms = elapsed.as_millis(),
            "Handshake completed successfully"
        );

        Ok(())
    }
    .instrument(handshake_span)
    .await
}
