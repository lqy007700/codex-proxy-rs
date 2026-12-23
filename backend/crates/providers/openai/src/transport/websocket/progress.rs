//! 共享 WS 建连的网络进展与前台等待期限

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::Instant,
};
use tokio_util::io::InspectReader;

#[derive(Clone)]
pub(super) struct OpeningProgress {
    pub(super) started_at: Instant,
    activity: Arc<Mutex<Activity>>,
}

struct Activity {
    latest: Instant,
    longest_gap: Duration,
    finished: bool,
}

impl Activity {
    fn advance(&mut self) {
        if self.finished {
            return;
        }
        let now = Instant::now();
        self.longest_gap = self.longest_gap.max(now.duration_since(self.latest));
        self.latest = now;
    }
}

impl OpeningProgress {
    pub(super) fn new() -> Self {
        let started_at = Instant::now();
        Self {
            started_at,
            activity: Arc::new(Mutex::new(Activity {
                latest: started_at,
                longest_gap: Duration::ZERO,
                finished: false,
            })),
        }
    }

    // TCP 连通后只计对端实际发来的数据，涵盖代理协商、TLS 和 HTTP Upgrade
    // 流只弱引用计时状态，不读取或保存握手内容
    pub(super) fn connected(&self, tcp: TcpStream) -> impl AsyncRead + AsyncWrite + Unpin + use<> {
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .advance();
        let activity = Arc::downgrade(&self.activity);
        InspectReader::new(tcp, move |bytes| {
            if !bytes.is_empty()
                && let Some(activity) = activity.upgrade()
            {
                activity
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .advance();
            }
        })
    }

    pub(super) fn finish(&self) {
        // 交接完成前仍可能有等待者持有状态，排除已升级连接收到的业务帧
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finished = true;
    }

    pub(super) fn deadline(&self, idle: Duration) -> Option<Instant> {
        let activity = self
            .activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 已经停滞的后台建连即使再次收到数据，也不能让后来的等待者重新计时
        if activity.longest_gap >= idle {
            return None;
        }
        Some(activity.latest + idle)
    }
}
