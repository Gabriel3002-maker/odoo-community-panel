//! What gets installed: the settings and the files made from them. Nothing here touches the system.

use std::collections::BTreeMap;

pub const PROJECT: &str = "odoopanel";
pub const NETWORK: &str = "odoo_community_net";
/// Fixed name of the proxy's container: the backend reads its access log.
pub const PROXY_CONTAINER: &str = "odoo-panel-proxy";
/// Where Traefik listens when the server's nginx stays in front.
pub const LOCAL_PORT: u16 = 8088;
/// Where developers reach the containers of their environments over SSH (the panel's own SSH door).
pub const SSH_PORT: u16 = 2222;
/// How long browsers keep to https for the panel after seeing the header: a month to start with.
const HSTS_SECONDS: u32 = 2_592_000;
const REGISTRY: &str = "ghcr.io/gabriel3002-maker/odoo-community-panel";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Proxy {
    /// Traefik owns ports 80 and 443 and gets the certificates itself.
    Traefik,
    /// The server's nginx keeps those ports and forwards our hosts to Traefik.
    Nginx,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub panel_host: String,
    pub apps_domain: String,
    pub proxy: Proxy,
    pub https: bool,
    pub email: String,
    pub backend_image: String,
    pub web_image: String,
    /// Folder with fullchain.pem and privkey.pem, for nginx.
    pub cert_dir: String,
}

#[derive(Clone, Debug)]
pub struct Secrets {
    pub db_password: String,
    pub jwt_secret: String,
}

/// Flags the user gave; `None` keeps what is already installed or the default.
#[derive(Default, Debug, Clone)]
pub struct Wanted {
    pub domain: Option<String>,
    pub panel_host: Option<String>,
    pub apps_domain: Option<String>,
    pub proxy: Option<Proxy>,
    pub https: Option<bool>,
    pub email: Option<String>,
    pub backend_image: Option<String>,
    pub web_image: Option<String>,
    pub cert_dir: Option<String>,
}

pub fn default_images() -> (String, String) {
    (format!("{REGISTRY}-backend:latest"), format!("{REGISTRY}-web:latest"))
}

// Everything below ends up inside YAML, nginx or .env files, so only plain characters pass.
fn only(value: &str, extra: &str, what: &str) -> Result<(), String> {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c)) {
        Ok(())
    } else {
        Err(format!("{what} no valido: '{value}'"))
    }
}

pub fn check_domain(value: &str, what: &str) -> Result<(), String> {
    only(value, ".-", what)?;
    let labels_ok = value
        .split('.')
        .all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'));
    if value.contains('.') && labels_ok && value == value.to_ascii_lowercase() {
        Ok(())
    } else {
        Err(format!("{what} no valido: '{value}' (ejemplo: midominio.com)"))
    }
}

impl Settings {
    /// Flags win over the saved `.env`. `nginx_present` decides the proxy of a new installation.
    pub fn resolve(wanted: &Wanted, saved: &BTreeMap<String, String>, nginx_present: bool) -> Result<Self, String> {
        let old = |key: &str| saved.get(key).filter(|v| !v.is_empty()).cloned();
        let domain = wanted.domain.clone();
        let panel_host = wanted
            .panel_host
            .clone()
            .or_else(|| domain.as_ref().map(|d| format!("panel.{d}")))
            .or_else(|| old("PANEL_HOST"))
            .ok_or("falta --dominio (ejemplo: --dominio midominio.com)")?;
        let apps_domain = wanted
            .apps_domain
            .clone()
            .or_else(|| domain.as_ref().map(|d| format!("odoo.{d}")))
            .or_else(|| old("APPS_DOMAIN"))
            .ok_or("falta --dominio o --entornos")?;
        let proxy = wanted
            .proxy
            .or_else(|| old("PROXY").map(|p| if p == "nginx" { Proxy::Nginx } else { Proxy::Traefik }))
            .unwrap_or(if nginx_present { Proxy::Nginx } else { Proxy::Traefik });
        let https = wanted
            .https
            .or_else(|| old("HTTPS").map(|v| v == "true"))
            .unwrap_or(true);
        let email = wanted
            .email
            .clone()
            .or_else(|| old("EMAIL"))
            .unwrap_or_default()
            .to_lowercase();
        let (backend, web) = default_images();
        let cert_dir = wanted
            .cert_dir
            .clone()
            .or_else(|| old("CERT_DIR"))
            .unwrap_or_else(|| format!("/etc/letsencrypt/live/{panel_host}"));
        let s = Settings {
            panel_host,
            apps_domain,
            proxy,
            https,
            email,
            backend_image: wanted
                .backend_image
                .clone()
                .or_else(|| old("BACKEND_IMAGE"))
                .unwrap_or(backend),
            web_image: wanted.web_image.clone().or_else(|| old("WEB_IMAGE")).unwrap_or(web),
            cert_dir,
        };
        s.check()?;
        Ok(s)
    }

    fn check(&self) -> Result<(), String> {
        check_domain(&self.panel_host, "direccion del panel")?;
        check_domain(&self.apps_domain, "dominio de los entornos")?;
        if self.panel_host == self.apps_domain || self.panel_host.ends_with(&format!(".{}", self.apps_domain)) {
            return Err("el panel no puede estar dentro del dominio de los entornos".into());
        }
        if !self.email.is_empty() {
            only(&self.email, "._+-@", "email")?;
            if !self.email.contains('@') {
                return Err("email no valido".into());
            }
        }
        if self.https && self.proxy == Proxy::Traefik && self.email.is_empty() {
            return Err("falta --email: Let's Encrypt lo pide para los certificados".into());
        }
        only(&self.backend_image, "./:_-", "imagen")?;
        only(&self.web_image, "./:_-", "imagen")?;
        only(&self.cert_dir, "./_-", "carpeta del certificado")?;
        Ok(())
    }

    pub fn scheme(&self) -> &'static str {
        if self.https {
            "https"
        } else {
            "http"
        }
    }

    pub fn panel_url(&self) -> String {
        format!("{}://{}", self.scheme(), self.panel_host)
    }

    pub fn env_file(&self, secrets: &Secrets) -> String {
        format!(
            "# Creado por odoo-panel-install. Contiene claves: no lo compartas.\n\
             PANEL_HOST={}\nAPPS_DOMAIN={}\nPROXY={}\nHTTPS={}\nEMAIL={}\nBACKEND_IMAGE={}\nWEB_IMAGE={}\nCERT_DIR={}\n\
             DB_PASSWORD={}\nJWT_SECRET={}\n",
            self.panel_host,
            self.apps_domain,
            if self.proxy == Proxy::Nginx { "nginx" } else { "traefik" },
            self.https,
            self.email,
            self.backend_image,
            self.web_image,
            self.cert_dir,
            secrets.db_password,
            secrets.jwt_secret,
        )
    }

    pub fn compose_file(&self) -> String {
        let mut command = vec![
            "--providers.docker=true".to_string(),
            "--providers.docker.exposedbydefault=false".into(),
            format!("--providers.docker.network={NETWORK}"),
            "--entrypoints.web.address=:80".into(),
            // Only the host and the time of each request: the panel reads them to switch off
            // development and staging environments that nobody uses.
            "--accesslog=true".into(),
            "--accesslog.format=json".into(),
            "--accesslog.fields.defaultmode=drop".into(),
            "--accesslog.fields.names.RequestHost=keep".into(),
            "--accesslog.fields.names.StartUTC=keep".into(),
        ];
        let mut ports = Vec::new();
        match self.proxy {
            Proxy::Nginx => {
                ports.push(format!("127.0.0.1:{LOCAL_PORT}:80"));
                command.push(
                    "--entrypoints.web.forwardedheaders.trustedips=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16".into(),
                );
            }
            Proxy::Traefik => {
                ports.push("80:80".into());
                if self.https {
                    ports.push("443:443".into());
                    command.extend([
                        "--entrypoints.web.http.redirections.entrypoint.to=websecure".into(),
                        "--entrypoints.web.http.redirections.entrypoint.scheme=https".into(),
                        "--entrypoints.websecure.address=:443".into(),
                        "--entrypoints.websecure.http.tls.certresolver=le".into(),
                        format!("--certificatesresolvers.le.acme.email={}", self.email),
                        "--certificatesresolvers.le.acme.storage=/certs/acme.json".into(),
                        "--certificatesresolvers.le.acme.httpchallenge.entrypoint=web".into(),
                    ]);
                }
            }
        }
        let list = |items: &[String]| items.iter().map(|i| format!("      - \"{i}\"\n")).collect::<String>();
        format!(
            r#"# Creado por odoo-panel-install; se vuelve a escribir al actualizar.
name: {PROJECT}

services:
  db:
    image: postgres:16-alpine
    restart: unless-stopped
    environment:
      POSTGRES_DB: panel
      POSTGRES_USER: panel
      POSTGRES_PASSWORD: ${{DB_PASSWORD}}
    volumes:
      - db:/var/lib/postgresql/data
    networks: [db]
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U panel -d panel"]
      interval: 5s
      retries: 20

  backend:
    image: {backend}
    restart: unless-stopped
    depends_on:
      db:
        condition: service_healthy
    environment:
      DATABASE_URL: postgres://panel:${{DB_PASSWORD}}@db:5432/panel
      JWT_SECRET: ${{JWT_SECRET}}
      BASE_DOMAIN: {apps}
      PUBLIC_SCHEME: {scheme}
      PUBLIC_URL: {url}/api
      ALLOW_REGISTRATION: "false"
      PROXY_CONTAINER: {PROXY_CONTAINER}
      DOCKER_NETWORK: {NETWORK}
      POSTGRES_IMAGE: postgres:16-alpine
      SSH_PORT: "{SSH_PORT}"
    # The SSH door into the environments' containers (a key per environment and a list of addresses).
    ports:
      - "0.0.0.0:{SSH_PORT}:{SSH_PORT}"
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock
    # The environments are not on these networks, so they cannot reach the API or its database.
    networks: [db, app]

  web:
    image: {web}
    restart: unless-stopped
    depends_on: [backend]
    networks: [app, edge]
    labels:
      - "traefik.enable=true"
      - "traefik.http.routers.{PROJECT}.rule=Host(`{host}`)"
      - "traefik.http.services.{PROJECT}.loadbalancer.server.port=80"
      - "traefik.docker.network={NETWORK}"

  proxy:
    image: traefik:v3.6
    container_name: {PROXY_CONTAINER}
    restart: unless-stopped
    # The access log grows with every request: keep only the last few MB.
    logging:
      driver: json-file
      options:
        max-size: "10m"
        max-file: "3"
    command:
{command}    ports:
{ports}    volumes:
      - /var/run/docker.sock:/var/run/docker.sock:ro
      - certs:/certs
    networks: [edge]

networks:
  db:
    internal: true
  app: {{}}
  edge:
    name: {NETWORK}
    external: true

volumes:
  db: {{}}
  certs: {{}}
"#,
            backend = self.backend_image,
            web = self.web_image,
            apps = self.apps_domain,
            scheme = self.scheme(),
            url = self.panel_url(),
            host = self.panel_host,
            command = list(&command),
            ports = list(&ports),
        )
    }

    /// The site added to the server's nginx. Other sites are not touched.
    pub fn nginx_site(&self) -> String {
        let names = format!("{} *.{}", self.panel_host, self.apps_domain);
        let forwarded = self.scheme();
        let location = format!(
            r#"    client_max_body_size 200m;

    location / {{
        proxy_pass http://127.0.0.1:{LOCAL_PORT};
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto {forwarded};
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $odoo_panel_upgrade;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }}
"#
        );
        let mut out = String::from(
            "# Creado por odoo-panel-install.\nmap $http_upgrade $odoo_panel_upgrade {\n    default upgrade;\n    ''      close;\n}\n\n",
        );
        if self.https {
            // Browsers are told to use only https for the panel's own address. The environments share
            // this site, and they are left out: the map gives them an empty value, which sends no header.
            out.push_str(&format!(
                "map $host $odoo_panel_hsts {{\n    default \"\";\n    {host} \"max-age={HSTS_SECONDS}\";\n}}\n\n",
                host = self.panel_host,
            ));
            out.push_str(&format!(
                "server {{\n    listen 80;\n    listen [::]:80;\n    server_name {names};\n    return 301 https://$host$request_uri;\n}}\n\n\
                 server {{\n    listen 443 ssl;\n    listen [::]:443 ssl;\n    server_name {names};\n\
                 \x20   ssl_certificate {cert}/fullchain.pem;\n    ssl_certificate_key {cert}/privkey.pem;\n\
                 \x20   add_header Strict-Transport-Security $odoo_panel_hsts always;\n{location}}}\n",
                cert = self.cert_dir,
            ));
        } else {
            out.push_str(&format!(
                "server {{\n    listen 80;\n    listen [::]:80;\n    server_name {names};\n{location}}}\n"
            ));
        }
        out
    }
}

pub fn parse_env(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(domain: &str) -> Wanted {
        Wanted {
            domain: Some(domain.into()),
            email: Some("yo@ejemplo.com".into()),
            ..Default::default()
        }
    }

    fn secrets() -> Secrets {
        Secrets {
            db_password: "d".repeat(32),
            jwt_secret: "j".repeat(48),
        }
    }

    #[test]
    fn a_domain_is_enough_for_a_new_server() {
        let s = Settings::resolve(&wanted("ejemplo.com"), &Default::default(), false).unwrap();
        assert_eq!(
            (s.panel_host.as_str(), s.apps_domain.as_str()),
            ("panel.ejemplo.com", "odoo.ejemplo.com")
        );
        assert_eq!(s.proxy, Proxy::Traefik);
        let compose = s.compose_file();
        assert!(compose.contains("\"443:443\"") && compose.contains("certresolver=le"));
        assert!(compose.contains("ALLOW_REGISTRATION: \"false\"") && compose.contains("Host(`panel.ejemplo.com`)"));
        // The SSH door into the containers is published on its own port, for IPv4 only.
        assert!(compose.contains("\"0.0.0.0:2222:2222\"") && compose.contains("SSH_PORT: \"2222\""));
        // Secrets stay in .env only.
        assert!(!compose.contains(&"j".repeat(48)));
    }

    #[test]
    fn an_existing_nginx_keeps_its_ports() {
        let s = Settings::resolve(&wanted("ejemplo.com"), &Default::default(), true).unwrap();
        assert_eq!(s.proxy, Proxy::Nginx);
        let compose = s.compose_file();
        assert!(compose.contains("\"127.0.0.1:8088:80\""));
        assert!(!compose.contains("\"80:80\"") && !compose.contains("443"));
        let site = s.nginx_site();
        assert!(site.contains("server_name panel.ejemplo.com *.odoo.ejemplo.com;"));
        assert!(site.contains("ssl_certificate /etc/letsencrypt/live/panel.ejemplo.com/fullchain.pem;"));
    }

    #[test]
    fn only_the_panels_own_address_gets_hsts() {
        let s = Settings::resolve(&wanted("ejemplo.com"), &Default::default(), true).unwrap();
        let site = s.nginx_site();
        assert!(site.contains("panel.ejemplo.com \"max-age=2592000\";"));
        assert!(site.contains("default \"\";"));
        assert!(site.contains("add_header Strict-Transport-Security $odoo_panel_hsts always;"));
        // Never over plain http, and never for the subdomains.
        assert!(!site.contains("includeSubDomains") && !site.contains("preload"));
        let mut plain = s.clone();
        plain.https = false;
        assert!(!plain.nginx_site().contains("Strict-Transport-Security"));
    }

    #[test]
    fn saved_settings_survive_an_update() {
        let first = Settings::resolve(&wanted("ejemplo.com"), &Default::default(), true).unwrap();
        let saved = parse_env(&first.env_file(&secrets()));
        // nginx is detected differently now, but the installation keeps its choice.
        let again = Settings::resolve(&Wanted::default(), &saved, false).unwrap();
        assert_eq!(again.env_file(&secrets()), first.env_file(&secrets()));
    }

    #[test]
    fn values_cannot_break_out_of_the_files() {
        for bad in ["a.com;\n", "a .com", "a.com`)", "-a.com", "sinpunto", "A.com"] {
            assert!(check_domain(bad, "x").is_err(), "{bad:?}");
        }
        let mut w = wanted("ejemplo.com");
        w.web_image = Some("x\n  privileged: true".into());
        assert!(Settings::resolve(&w, &Default::default(), false).is_err());
        let mut w = wanted("ejemplo.com");
        w.email = None;
        assert!(Settings::resolve(&w, &Default::default(), false).is_err());
    }
}
