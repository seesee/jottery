use std::env;

/// Limits on the anonymous credential routes. See `rate_limit`.
#[derive(Clone)]
pub struct RateLimitConfig {
    pub enabled: bool,
    /// Proxies in front of this server that append to X-Forwarded-For. Zero
    /// means the header is ignored, because a client can send any value.
    pub trusted_proxy_hops: usize,
    pub auth_per_minute: u32,
    pub register_per_hour: u32,
    pub status_per_minute: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trusted_proxy_hops: 0,
            // Generous enough that clients sharing one address, behind a proxy
            // this server can't see past, still don't get in each other's way.
            auth_per_minute: 20,
            register_per_hour: 20,
            status_per_minute: 60,
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub port: u16,
    pub max_payload_size: usize,
    pub cors_allowed_origins: Option<Vec<String>>,

    // Security settings
    pub session_expiry_days: i64,
    pub default_admin_email: String,
    /// `None` when unset. There is deliberately no default: a fresh install gets
    /// a generated password instead of a published one (see `bootstrap`).
    pub default_admin_password: Option<String>,

    // Password hashing (Argon2id parameters)
    pub argon2_m_cost: u32,  // Memory cost in KiB
    pub argon2_t_cost: u32,  // Time cost (iterations)
    pub argon2_p_cost: u32,  // Parallelism (threads)

    // User settings
    pub default_storage_quota_mb: i64,
    pub default_max_upload_size_mb: i64,
    pub default_inbox_max_items: i64,
    pub default_inbox_max_size_mb: i64,

    // Password policy
    // Options: "none" (length only), "basic" (2 of 4 classes), "standard" (3 of 4), "strong" (all 4)
    pub password_complexity: String,

    // Security headers
    pub enable_hsts: bool, // Strict-Transport-Security (only enable for HTTPS deployments)

    pub rate_limit: RateLimitConfig,

    // Input validation limits
    pub max_device_name_length: usize,
    pub max_inbox_content_size: usize,
    pub max_note_content_size: usize,
    pub max_tag_length: usize,
    pub max_tags_per_note: usize,

    /// Refuse pushes that would take an account past its storage quota. Off unless
    /// asked for: quotas were never enforced before, so an account can already be
    /// over one, and a refused push stops that device's sync.
    pub enforce_storage_quota: bool,

    /// How often an open event stream checks that its device may still have one.
    pub sse_recheck_secs: u64,

    /// Where the built admin dashboard and user portal are (`admin/dist`).
    pub admin_dist_dir: std::path::PathBuf,

    /// Refuse the old sync format to every account, not only to those that have moved
    /// to a sealed vault. No setting turns it on: it is off until the release whose
    /// clients can move an account, and always on from then.
    pub refuse_old_format: bool,

    /// Let an account get a sealed vault: a first key, or a move from the old format or to
    /// a new key. Off until a release whose clients can all read one, as there is no way
    /// back for an account that has it. One that has it already goes on working.
    pub sealed_sync: bool,
}

/// Where `admin/dist` is in the source tree this binary was built from. Right in
/// the Docker image and in a checkout; anywhere else, set `ADMIN_DIST_DIR`.
pub fn default_admin_dist_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("admin/dist")
}

impl Config {
    pub fn from_env() -> Self {
        dotenvy::dotenv().ok();

        Self::from_lookup(|name| env::var(name).ok())
    }

    /// Build a configuration from named settings, which is `from_env` without the
    /// process environment. A value that doesn't parse falls back to the default,
    /// with a warning in the log.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let (config, warnings) = Self::from_lookup_reporting(lookup);
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        config
    }

    /// As `from_lookup`, returning the warnings rather than logging them: one for
    /// each setting that is present but can't be used as it is.
    pub fn from_lookup_reporting(lookup: impl Fn(&str) -> Option<String>) -> (Self, Vec<String>) {
        let warnings = std::cell::RefCell::new(Vec::new());
        let warn = |message: String| warnings.borrow_mut().push(message);

        // A number or a true/false: the default when absent or unparsable.
        macro_rules! setting {
            ($name:expr, $default:expr) => {
                parsed_setting(&lookup, &warn, $name, $default)
            };
        }
        let text = |name: &str, default: &str| lookup(name).unwrap_or_else(|| default.to_string());

        // Parse CORS allowed origins from comma-separated list
        let cors_allowed_origins: Option<Vec<String>> = lookup("CORS_ALLOWED_ORIGINS").map(|origins| {
            origins
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        });
        if let Some(origins) = &cors_allowed_origins {
            let unusable: Vec<&String> = origins
                .iter()
                .filter(|origin| axum::http::HeaderValue::from_str(origin).is_err())
                .collect();
            if !unusable.is_empty() {
                warn(format!(
                    "CORS_ALLOWED_ORIGINS: ignoring {unusable:?}, which can't be an origin"
                ));
            }
        }

        // Exactly "true" in any case turns it on, as it always has. Anything
        // other than true or false is reported, because it leaves HSTS off.
        let enable_hsts = match lookup("ENABLE_HSTS") {
            None => false,
            Some(value) => match value.to_lowercase().as_str() {
                "true" => true,
                "false" => false,
                _ => {
                    warn(format!(
                        "ENABLE_HSTS={value:?} is not true or false: HSTS and cookie sessions stay off"
                    ));
                    false
                }
            },
        };

        let rate_limit = {
            let defaults = RateLimitConfig::default();
            RateLimitConfig {
                enabled: setting!("RATE_LIMIT_ENABLED", defaults.enabled),
                trusted_proxy_hops: setting!("TRUSTED_PROXY_HOPS", defaults.trusted_proxy_hops),
                auth_per_minute: setting!("RATE_LIMIT_AUTH_PER_MINUTE", defaults.auth_per_minute),
                register_per_hour: setting!("RATE_LIMIT_REGISTER_PER_HOUR", defaults.register_per_hour),
                status_per_minute: setting!("RATE_LIMIT_STATUS_PER_MINUTE", defaults.status_per_minute),
            }
        };

        let config = Config {
            database_url: text("DATABASE_URL", "sqlite:jottery.db"),
            port: setting!("PORT", 3030),
            // 100MB global limit (per-user limits checked in handlers)
            max_payload_size: setting!("MAX_PAYLOAD_SIZE", 104_857_600),
            cors_allowed_origins,

            // Security settings
            session_expiry_days: setting!("SESSION_EXPIRY_DAYS", 1),
            default_admin_email: text("DEFAULT_ADMIN_EMAIL", "admin@localhost"),
            default_admin_password: lookup("DEFAULT_ADMIN_PASSWORD")
                .filter(|password| !password.is_empty()),

            // Password hashing (Argon2id parameters)
            argon2_m_cost: setting!("ARGON2_M_COST", 19456), // 19 MiB
            argon2_t_cost: setting!("ARGON2_T_COST", 2),
            argon2_p_cost: setting!("ARGON2_P_COST", 1),

            // User settings
            default_storage_quota_mb: setting!("DEFAULT_STORAGE_QUOTA_MB", 1000),
            default_max_upload_size_mb: setting!("DEFAULT_MAX_UPLOAD_SIZE_MB", 5),
            default_inbox_max_items: setting!("DEFAULT_INBOX_MAX_ITEMS", 100),
            default_inbox_max_size_mb: setting!("DEFAULT_INBOX_MAX_SIZE_MB", 10),

            // Password complexity: none, basic, standard (default), strong
            password_complexity: text("PASSWORD_COMPLEXITY", "standard").to_lowercase(),

            // HSTS: Enable only for HTTPS deployments (default: false for dev compatibility)
            enable_hsts,

            rate_limit,

            // Input validation limits. The two tag limits apply to inbox
            // submissions: a note's tags are encrypted, so the server can't see them.
            max_device_name_length: setting!("MAX_DEVICE_NAME_LENGTH", 255),
            max_inbox_content_size: setting!("MAX_INBOX_CONTENT_SIZE", 1_048_576), // 1MB
            max_note_content_size: setting!("MAX_NOTE_CONTENT_SIZE", 10_485_760),  // 10MB
            max_tag_length: setting!("MAX_TAG_LENGTH", 100),
            max_tags_per_note: setting!("MAX_TAGS_PER_NOTE", 50),

            enforce_storage_quota: setting!("ENFORCE_STORAGE_QUOTA", false),
            sse_recheck_secs: setting!("SSE_RECHECK_SECS", 60),
            admin_dist_dir: lookup("ADMIN_DIST_DIR")
                .filter(|dir| !dir.trim().is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(default_admin_dist_dir),

            refuse_old_format: false,
            sealed_sync: setting!("SEALED_SYNC", false),
        };

        (config, warnings.into_inner())
    }
}

/// The value of setting `name`, or `default` when it is absent or doesn't parse.
/// The second case is reported through `warn`.
fn parsed_setting<T: std::str::FromStr + std::fmt::Display>(
    lookup: &impl Fn(&str) -> Option<String>,
    warn: &impl Fn(String),
    name: &str,
    default: T,
) -> T {
    match lookup(name) {
        None => default,
        Some(value) => match value.parse() {
            Ok(parsed) => parsed,
            Err(_) => {
                warn(format!("{name}={value:?} can't be used: using the default, {default}"));
                default
            }
        },
    }
}
