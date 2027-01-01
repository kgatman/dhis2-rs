//! Telling Java which rows Rust has written (ADR 0010).
//!
//! Java servers sharing a database announce their changes on a Redis channel and evict from
//! Hibernate's second-level cache what the others announce. Java counterparts:
//! `PostCacheEventPublisher` (writes the messages) and `CacheInvalidationListener` (reads them),
//! both active only with `redis.cache.invalidation.enabled = on`.

use std::time::Duration;

use dhis_config::{ConfigurationKey as K, DhisConfigurationProvider};
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use redis::{Client, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo, RedisResult};
use tracing::{error, warn};

/// `CacheInvalidationMessagePublisher`'s channel.
const CHANNEL: &str = "dhis2_cache_invalidation";

/// A change of one entity (`CacheEventOperation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Insert,
    Update,
    Delete,
}

impl Change {
    /// The operations to announce. Java evicts only the entity for an `update`; a list sorted or
    /// filtered by the changed property would stay as cached. `delete` evicts the entity and all
    /// cached queries of its class (Java clears both after its own metadata imports).
    fn operations(self) -> &'static [&'static str] {
        match self {
            Change::Insert => &["insert"],
            Change::Update | Change::Delete => &["delete"],
        }
    }
}

/// The connection to the Redis server whose channel Java listens on.
pub struct CacheInvalidation {
    connection: ConnectionManager,
    /// `cacheInvalidationServerId`: Java ignores messages with its own id.
    server_id: String,
}

impl CacheInvalidation {
    /// `None` when `dhis.conf` leaves Java without the listener, or Rust without the means to
    /// reach it. Must be called within a Tokio runtime; connects on first use.
    pub fn from_config(config: &DhisConfigurationProvider) -> Option<Self> {
        if !config.is_enabled(K::REDIS_CACHE_INVALIDATION_ENABLED) {
            return None;
        }
        if config.is_enabled(K::REDIS_USE_SSL) {
            warn!("redis.use.ssl is not supported; Java serves all writes");
            return None;
        }
        // ADR 0010, part 3: with the default file, an object that was asked for before Rust
        // created it stays "not found" in Java for up to an hour
        let ehcache = config.get_property(K::CACHE_EHCACHE_CONFIG_FILE);
        if ehcache.is_none_or(|f| f.is_empty() || f == "classpath:ehcache.xml") {
            warn!("cache.ehcache.config.file is not set (ADR 0010); Java serves all writes");
            return None;
        }
        match Self::connect(config) {
            Ok(connection) => Some(Self {
                connection,
                server_id: dhis_core_model::uid::generate_uid(),
            }),
            Err(e) => {
                warn!("Redis settings not usable ({e}); Java serves all writes");
                None
            }
        }
    }

    fn connect(config: &DhisConfigurationProvider) -> RedisResult<ConnectionManager> {
        let host = config.get_property(K::REDIS_HOST).unwrap_or_default();
        let port = config
            .get_property(K::REDIS_PORT)
            .and_then(|p| p.parse().ok())
            .ok_or((redis::ErrorKind::InvalidClientConfig, "redis.port"))?;
        let mut settings = RedisConnectionInfo::default();
        if let Some(p) = config
            .get_property(K::REDIS_PASSWORD)
            .filter(|p| !p.is_empty())
        {
            settings = settings.set_password(p);
        }
        let info = ConnectionAddr::Tcp(host, port)
            .into_connection_info()?
            .set_redis_settings(settings);
        Client::open(info)?.get_connection_manager_lazy(
            ConnectionManagerConfig::new()
                .set_connection_timeout(Some(Duration::from_secs(2)))
                .set_response_timeout(Some(Duration::from_secs(2)))
                .set_number_of_retries(1),
        )
    }

    /// Whether anyone listens on the channel right now. Asked before a write: without a listener
    /// Java would keep serving what it has cached.
    pub async fn has_listener(&self) -> bool {
        let answer: RedisResult<(String, u64)> = redis::cmd("PUBSUB")
            .arg("NUMSUB")
            .arg(CHANNEL)
            .query_async(&mut self.connection.clone())
            .await;
        match answer {
            Ok((_, listeners)) => listeners > 0,
            Err(e) => {
                warn!("Redis not reachable: {e}");
                false
            }
        }
    }

    /// Announces a committed change.
    pub async fn publish(&self, change: Change, klass: &str, id: i64) {
        for operation in change.operations() {
            self.send(&format!("{operation}:{klass}:{id}")).await;
        }
    }

    /// Announces that the collection `role` (`<class>.<property>`) of some objects has changed.
    pub async fn publish_collection(&self, klass: &str, property: &str, owners: &[i64]) {
        for owner in owners {
            self.send(&format!("collection:{klass}:{klass}.{property}:{owner}"))
                .await;
        }
    }

    /// The rows cannot be taken back at this point, so a failure is retried and then only logged.
    async fn send(&self, change: &str) {
        let message = format!("{}:{change}", self.server_id);
        let mut tries = 0;
        loop {
            let sent: RedisResult<u64> = redis::cmd("PUBLISH")
                .arg(CHANNEL)
                .arg(&message)
                .query_async(&mut self.connection.clone())
                .await;
            tries += 1;
            match sent {
                Ok(0) => error!("no Java server received the change {change}"),
                Ok(_) => {}
                Err(e) if tries < 5 => {
                    warn!("change {change} not announced yet: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Err(e) => error!("Java was not told about {change} and may serve old data: {e}"),
            }
            break;
        }
    }
}
