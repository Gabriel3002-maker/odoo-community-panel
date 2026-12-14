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
}

impl Config {
    pub fn from_env() -> Self {
        let get = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.to_string());
        Self {
            server_addr: get("SERVER_ADDR", "127.0.0.1:8081"),
            database_url: get(
                "DATABASE_URL",
                "postgres://user:password@localhost:5432/odoo_community",
            ),
            jwt_secret: get("JWT_SECRET", "change-me-in-production"),
            base_domain: get("BASE_DOMAIN", "localhost"),
            public_url: get("PUBLIC_URL", "http://localhost:8081"),
            docker_network: get("DOCKER_NETWORK", "odoo_community_net"),
            odoo_image: get("ODOO_IMAGE", "odoo:17.0"),
            postgres_image: get("POSTGRES_IMAGE", "postgres:15-alpine"),
        }
    }
}
