use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    pub server_addr: String,
    pub database_url: String,
    pub jwt_secret: String,
    pub base_domain: String,
    pub public_url: String,
    pub docker_network: String,
    pub odoo_image: String,
    pub postgres_image: String,
    /// "https" when the proxy in front of the environments terminates TLS.
    pub public_scheme: String,
    /// ALLOW_REGISTRATION=false: accounts are only made with `create-user`.
    pub allow_registration: bool,
    /// Name of the proxy's container. Its access log shows which environments are being used; without
    /// it nothing is ever switched off for inactivity.
    pub proxy_container: Option<String>,
    /// Hours without use before a development or staging environment is switched off (0 = never).
    pub idle_stop_hours: i32,
    /// Most memory and CPU an environment may take, so that one cannot starve the rest of the
    /// server (0 = no limit).
    pub odoo_memory_mb: i64,
    pub db_memory_mb: i64,
    pub odoo_cpus: f64,
}

const DEFAULT_SECRET: &str = "change-me-in-production";

impl Config {
    pub fn from_env() -> Self {
        let get = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.to_string());
        Self {
            server_addr: get("SERVER_ADDR", "127.0.0.1:8081"),
            database_url: get("DATABASE_URL", "postgres://user:password@localhost:5432/odoo_community"),
            jwt_secret: get("JWT_SECRET", DEFAULT_SECRET),
            base_domain: get("BASE_DOMAIN", "localhost"),
            public_url: get("PUBLIC_URL", "http://localhost:8081"),
            docker_network: get("DOCKER_NETWORK", "odoo_community_net"),
            odoo_image: get("ODOO_IMAGE", "odoo:17.0"),
            postgres_image: get("POSTGRES_IMAGE", "postgres:15-alpine"),
            public_scheme: get("PUBLIC_SCHEME", "http"),
            allow_registration: get("ALLOW_REGISTRATION", "true") != "false",
            proxy_container: Some(get("PROXY_CONTAINER", "")).filter(|name| !name.is_empty()),
            idle_stop_hours: get("IDLE_STOP_HOURS", "6").parse().unwrap_or(6),
            odoo_memory_mb: get("ODOO_MEMORY_MB", "1536").parse().unwrap_or(1536),
            db_memory_mb: get("DB_MEMORY_MB", "768").parse().unwrap_or(768),
            odoo_cpus: get("ODOO_CPUS", "1.5").parse().unwrap_or(1.5),
        }
    }

    /// The default secret is public: it is only accepted for a panel on the local machine.
    pub fn check(&self) -> anyhow::Result<()> {
        let local = self.base_domain == "localhost" || self.base_domain == "localtest.me";
        if !local && (self.jwt_secret == DEFAULT_SECRET || self.jwt_secret.len() < 32) {
            anyhow::bail!("define JWT_SECRET con al menos 32 caracteres aleatorios");
        }
        Ok(())
    }

    pub fn environment_url(&self, name: &str) -> String {
        format!("{}://{name}.{}", self.public_scheme, self.base_domain)
    }
}
