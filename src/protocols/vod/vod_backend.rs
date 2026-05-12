use anyhow::{anyhow, Context, Result};
use std::future::Future;
use std::io::ErrorKind;
use std::path::Path;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::protocols::vod::vod::VodPackageTask;
use crate::utils::config::{VodConfig, VodPackagingBackend};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone)]
pub(crate) struct VodPackageClaim {
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct VodPackageLeaseMeta {
    owner: Option<String>,
    expires_at_ms: Option<u64>,
}

trait VodPackagingBackendDriver: Send + Sync {
    fn claim_task<'a>(
        &'a self,
        task: &'a VodPackageTask,
    ) -> BoxFuture<'a, Result<Option<VodPackageClaim>>>;

    fn release_task_claim<'a>(
        &'a self,
        task: &'a VodPackageTask,
        claim: &'a VodPackageClaim,
    ) -> BoxFuture<'a, Result<()>>;
}

pub(crate) struct VodPackagingCoordinator {
    driver: Box<dyn VodPackagingBackendDriver>,
}

impl VodPackagingCoordinator {
    pub(crate) fn new(config: &VodConfig) -> Self {
        Self {
            driver: build_backend_driver(config),
        }
    }

    pub(crate) async fn claim_task(
        &self,
        task: &VodPackageTask,
    ) -> Result<Option<VodPackageClaim>> {
        self.driver.claim_task(task).await
    }

    pub(crate) async fn release_task_claim(
        &self,
        task: &VodPackageTask,
        claim: &VodPackageClaim,
    ) -> Result<()> {
        self.driver.release_task_claim(task, claim).await
    }
}

struct LocalBackendDriver;

impl VodPackagingBackendDriver for LocalBackendDriver {
    fn claim_task<'a>(
        &'a self,
        _task: &'a VodPackageTask,
    ) -> BoxFuture<'a, Result<Option<VodPackageClaim>>> {
        Box::pin(async { Ok(Some(VodPackageClaim { owner: None })) })
    }

    fn release_task_claim<'a>(
        &'a self,
        _task: &'a VodPackageTask,
        _claim: &'a VodPackageClaim,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct FilesystemLeaseBackendDriver {
    node_id: String,
    lease_ttl_ms: u64,
}

impl VodPackagingBackendDriver for FilesystemLeaseBackendDriver {
    fn claim_task<'a>(
        &'a self,
        task: &'a VodPackageTask,
    ) -> BoxFuture<'a, Result<Option<VodPackageClaim>>> {
        Box::pin(async move {
            let lease_owner = self.node_id.clone();
            let lease_path = Path::new(&task.lease_file);
            let expires_at_ms = now_ms().saturating_add(self.lease_ttl_ms.max(1_000));
            let new_meta = VodPackageLeaseMeta {
                owner: Some(lease_owner.clone()),
                expires_at_ms: Some(expires_at_ms),
            };

            if let Some(parent) = lease_path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .with_context(|| format!("create VOD lease dir {}", parent.display()))?;
            }

            match tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(lease_path)
                .await
            {
                Ok(_) => {
                    write_vod_package_lease_meta(&task.lease_file, &new_meta).await?;
                    return Ok(Some(VodPackageClaim {
                        owner: Some(lease_owner),
                    }));
                }
                Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                    return Err(error).with_context(|| {
                        format!("create VOD package lease file {}", lease_path.display())
                    });
                }
                Err(_) => {}
            }

            let existing = read_vod_package_lease_meta(lease_path);
            let now = now_ms();
            let existing_owner = existing.owner.unwrap_or_default();
            let expired = existing
                .expires_at_ms
                .is_none_or(|expires_at| expires_at <= now);
            if existing_owner == lease_owner {
                write_vod_package_lease_meta(&task.lease_file, &new_meta).await?;
                return Ok(Some(VodPackageClaim {
                    owner: Some(lease_owner),
                }));
            }
            if !expired {
                return Ok(None);
            }

            match tokio::fs::remove_file(lease_path).await {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("remove expired VOD lease {}", lease_path.display())
                    });
                }
            }

            match tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(lease_path)
                .await
            {
                Ok(_) => {
                    write_vod_package_lease_meta(&task.lease_file, &new_meta).await?;
                    Ok(Some(VodPackageClaim {
                        owner: Some(lease_owner),
                    }))
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(None),
                Err(error) => Err(error).with_context(|| {
                    format!("recreate expired VOD lease {}", lease_path.display())
                }),
            }
        })
    }

    fn release_task_claim<'a>(
        &'a self,
        task: &'a VodPackageTask,
        claim: &'a VodPackageClaim,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let lease_path = Path::new(&task.lease_file);
            let lease_meta = read_vod_package_lease_meta(lease_path);
            if let Some(owner) = claim.owner.as_deref() {
                if lease_meta
                    .owner
                    .as_deref()
                    .is_some_and(|current| current != owner)
                {
                    return Ok(());
                }
            }

            match tokio::fs::remove_file(lease_path).await {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error)
                    .with_context(|| format!("remove VOD package lease {}", lease_path.display())),
            }
        })
    }
}

struct UnsupportedQueueBackendDriver {
    backend: VodPackagingBackend,
}

impl VodPackagingBackendDriver for UnsupportedQueueBackendDriver {
    fn claim_task<'a>(
        &'a self,
        task: &'a VodPackageTask,
    ) -> BoxFuture<'a, Result<Option<VodPackageClaim>>> {
        Box::pin(async move {
            Err(anyhow!(
                "VOD packaging backend '{}' is not implemented yet for asset {}",
                backend_name(self.backend),
                task.asset_id
            ))
        })
    }

    fn release_task_claim<'a>(
        &'a self,
        _task: &'a VodPackageTask,
        _claim: &'a VodPackageClaim,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

fn build_backend_driver(config: &VodConfig) -> Box<dyn VodPackagingBackendDriver> {
    match config.package_backend {
        VodPackagingBackend::Local => Box::new(LocalBackendDriver),
        VodPackagingBackend::FilesystemLease => Box::new(FilesystemLeaseBackendDriver {
            node_id: config.package_node_id.clone(),
            lease_ttl_ms: config.package_lease_ttl_ms,
        }),
        VodPackagingBackend::RedisQueue | VodPackagingBackend::DbQueue => {
            Box::new(UnsupportedQueueBackendDriver {
                backend: config.package_backend,
            })
        }
    }
}

pub(crate) fn read_vod_package_lease_snapshot(path: &Path) -> (Option<String>, Option<u64>) {
    let meta = read_vod_package_lease_meta(path);
    (meta.owner, meta.expires_at_ms)
}

pub(crate) fn backend_name(backend: VodPackagingBackend) -> &'static str {
    match backend {
        VodPackagingBackend::Local => "local",
        VodPackagingBackend::FilesystemLease => "filesystem_lease",
        VodPackagingBackend::RedisQueue => "redis_queue",
        VodPackagingBackend::DbQueue => "db_queue",
    }
}

fn read_vod_package_lease_meta(path: &Path) -> VodPackageLeaseMeta {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return VodPackageLeaseMeta::default();
    };
    parse_vod_package_lease_meta(&raw)
}

fn parse_vod_package_lease_meta(raw: &str) -> VodPackageLeaseMeta {
    let mut meta = VodPackageLeaseMeta::default();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "owner" => {
                let owner = value.trim();
                if !owner.is_empty() {
                    meta.owner = Some(owner.to_string());
                }
            }
            "expires_at_ms" => meta.expires_at_ms = value.trim().parse().ok(),
            _ => {}
        }
    }
    meta
}

async fn write_vod_package_lease_meta(path: &str, meta: &VodPackageLeaseMeta) -> Result<()> {
    let serialized = format!(
        "owner={}\nexpires_at_ms={}\n",
        meta.owner.as_deref().unwrap_or_default(),
        option_u64_text(meta.expires_at_ms),
    );
    if let Some(parent) = Path::new(path).parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create VOD package lease directory {}", parent.display()))?;
    }
    tokio::fs::write(path, serialized)
        .await
        .with_context(|| format!("write VOD package lease file {path}"))?;
    Ok(())
}

fn option_u64_text(value: Option<u64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
