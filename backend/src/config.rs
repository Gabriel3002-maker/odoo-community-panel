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
    /// Postgres for Odoo 20 and later, which needs PostgreSQL 16 or newer.
    pub postgres_image_20: String,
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
    /// Port of the SSH door into the environments (0 = closed).
    pub ssh_port: u16,
    /// Name people connect to for SSH; the panel's own host when left out.
    pub ssh_host: Option<String>,
}

const DEFAULT_SECRET: &str = "change-me-in-production";

/// The number before the dot of an Odoo version ("19.0" is 19); 0 when it is not a number.
pub fn odoo_major(odoo_version: &str) -> u32 {
    odoo_version.split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0)
}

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
            postgres_image_20: get("POSTGRES_IMAGE_20", "postgres:16-alpine"),
            public_scheme: get("PUBLIC_SCHEME", "http"),
            allow_registration: get("ALLOW_REGISTRATION", "true") != "false",
            proxy_container: Some(get("PROXY_CONTAINER", "")).filter(|name| !name.is_empty()),
            idle_stop_hours: get("IDLE_STOP_HOURS", "6").parse().unwrap_or(6),
            odoo_memory_mb: get("ODOO_MEMORY_MB", "1536").parse().unwrap_or(1536),
            db_memory_mb: get("DB_MEMORY_MB", "768").parse().unwrap_or(768),
            odoo_cpus: get("ODOO_CPUS", "1.5").parse().unwrap_or(1.5),
            ssh_port: get("SSH_PORT", "2222").parse().unwrap_or(2222),
            ssh_host: Some(get("SSH_HOST", "")).filter(|h| !h.is_empty()),
        }
    }

    /// The Postgres image a new database of this Odoo version is made with.
    pub fn postgres_for(&self, odoo_version: &str) -> String {
        if odoo_major(odoo_version) >= 20 {
            self.postgres_image_20.clone()
        } else {
            self.postgres_image.clone()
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

    /// Where people open the panel, for the links in mails. `PUBLIC_URL` points at the API, which is
    /// the panel's address plus `/api` when a web server sits in front.
    pub fn panel_url(&self) -> String {
        let url = self.public_url.trim_end_matches('/');
        url.strip_suffix("/api").unwrap_or(url).to_string()
    }

    /// What to put after `ssh` to reach the environments: `SSH_HOST`, or the panel's own host.
    pub fn ssh_host_name(&self) -> String {
        self.ssh_host.clone().unwrap_or_else(|| {
            let panel = self.panel_url();
            let host = panel.split("://").nth(1).unwrap_or(&panel);
            host.split(['/', ':']).next().unwrap_or(host).to_string()
        })
    }

    pub fn environment_url(&self, name: &str) -> String {
        format!("{}://{name}.{}", self.public_scheme, self.base_domain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_url_drops_the_api_suffix() {
        let mut c = Config::from_env();
        for (given, want) in [
            ("https://panel.ejemplo.com/api", "https://panel.ejemplo.com"),
            ("https://panel.ejemplo.com/api/", "https://panel.ejemplo.com"),
            ("https://panel.ejemplo.com", "https://panel.ejemplo.com"),
            ("http://localhost:8081", "http://localhost:8081"),
        ] {
            c.public_url = given.into();
            assert_eq!(c.panel_url(), want, "{given}");
        }
    }

    #[test]
    fn odoo_20_gets_a_newer_postgres() {
        let mut c = Config::from_env();
        c.postgres_image = "postgres:15-alpine".into();
        c.postgres_image_20 = "postgres:16-alpine".into();
        for old in ["16.0", "17.0", "18.0", "19.0"] {
            assert_eq!(c.postgres_for(old), "postgres:15-alpine", "{old}");
        }
        for new in ["20.0", "21.0"] {
            assert_eq!(c.postgres_for(new), "postgres:16-alpine", "{new}");
        }
        assert_eq!(odoo_major("19.0"), 19);
        assert_eq!(odoo_major("master"), 0);
    }
}
