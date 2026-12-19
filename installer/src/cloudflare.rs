//! With a Cloudflare API token the installer creates the DNS records and the wildcard
//! certificate itself, so nobody has to do it by hand. Standard library only: the API is
//! called through `curl`, and the token travels on its stdin, never on a command line.

use crate::{output, say, show, write_private};
use std::{fs, path::Path};

/// Where certbot keeps what it issues for the panel. Apart from /etc/letsencrypt so the
/// server's own certbot never tries to renew this one without the Cloudflare plugin.
pub const CERT_ROOT: &str = "/etc/odoo-panel-certs";
const IMAGE: &str = "certbot/dns-cloudflare:latest";
const API: &str = "https://api.cloudflare.com/client/v4";
const CRON: &str = "/etc/cron.d/odoo-panel-certs";

pub struct DnsPlan {
    pub zone_id: String,
    pub zone: String,
    pub ip: String,
    /// Hosts that get a new A record.
    pub create: Vec<String>,
    /// Hosts that already point at this server.
    pub present: Vec<String>,
}

pub fn token_ok(token: &str) -> bool {
    (20..=100).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Escapes a value for a curl config file.
fn quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Every string value of `"key":"value"` in a JSON text, in order. Enough for the few fields we
/// read from Cloudflare's compact answers.
fn values(text: &str, key: &str) -> Vec<String> {
    let pattern = format!("\"{key}\":\"");
    let (mut found, mut rest) = (Vec::new(), text);
    while let Some(at) = rest.find(&pattern) {
        let tail = &rest[at + pattern.len()..];
        let (mut value, mut escaped, mut used) = (String::new(), false, 0);
        for c in tail.chars() {
            used += c.len_utf8();
            if escaped {
                value.push(c);
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                break;
            } else {
                value.push(c);
            }
        }
        found.push(value);
        rest = &tail[used..];
    }
    found
}

fn call(token: &str, method: &str, path: &str, body: Option<&str>) -> Result<String, String> {
    // Only tests point this somewhere else.
    let api = std::env::var("ODOO_PANEL_CLOUDFLARE_API").unwrap_or_else(|_| API.to_string());
    let mut config = format!(
        "silent\nshow-error\ngloboff\nmax-time = 40\nrequest = \"{method}\"\nurl = \"{api}{path}\"\n\
         header = \"Authorization: Bearer {token}\"\nheader = \"Content-Type: application/json\"\n"
    );
    if let Some(body) = body {
        config.push_str(&format!("data = \"{}\"\n", quote(body)));
    }
    let text = output("curl", &["-K", "-"], Some(&config))?;
    if text.contains("\"success\":true") {
        return Ok(text);
    }
    let message = values(&text, "message")
        .into_iter()
        .next()
        .unwrap_or_else(|| "respuesta inesperada".into());
    Err(format!("Cloudflare dice: {message}"))
}

/// The public address of this server, asked to Cloudflare itself.
fn server_ip() -> Result<String, String> {
    let trace = output(
        "curl",
        &["-4", "-s", "-m", "10", "https://cloudflare.com/cdn-cgi/trace"],
        None,
    )
    .map_err(|_| "no pude averiguar la IP publica del servidor (sin acceso a cloudflare.com)".to_string())?;
    let ip = trace
        .lines()
        .find_map(|l| l.strip_prefix("ip="))
        .unwrap_or("")
        .trim()
        .to_string();
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok()) {
        Ok(ip)
    } else {
        Err("no pude averiguar la IP publica del servidor".into())
    }
}

/// The zone that holds `host`: the host itself or the closest parent the token can see.
fn find_zone(token: &str, host: &str) -> Result<(String, String), String> {
    let labels: Vec<&str> = host.split('.').collect();
    for start in 0..labels.len().saturating_sub(1) {
        let candidate = labels[start..].join(".");
        let text = call(token, "GET", &format!("/zones?name={candidate}"), None)?;
        if !text.contains("\"result\":[]") {
            if let Some(id) = values(&text, "id").into_iter().next() {
                return Ok((id, candidate));
            }
        }
    }
    Err(format!(
        "no encuentro la zona de {host} en Cloudflare: el token tiene que poder ver el dominio"
    ))
}

fn records(token: &str, zone_id: &str, host: &str) -> Result<Vec<(String, String)>, String> {
    let text = call(token, "GET", &format!("/zones/{zone_id}/dns_records?name={host}"), None)?;
    Ok(values(&text, "type")
        .into_iter()
        .zip(values(&text, "content"))
        .collect())
}

/// Looks at what exists, changes nothing. An existing record that points elsewhere is an error:
/// it is never overwritten.
pub fn plan(token: &str, panel_host: &str, apps_domain: &str) -> Result<DnsPlan, String> {
    if !token_ok(token) {
        return Err("el token de Cloudflare no tiene el formato esperado (solo letras, numeros, - y _)".into());
    }
    let (zone_id, zone) = find_zone(token, panel_host)?;
    if !(apps_domain == zone || apps_domain.ends_with(&format!(".{zone}"))) {
        return Err(format!(
            "{apps_domain} no esta en la zona {zone}: con token los dos dominios deben ser de la misma zona"
        ));
    }
    let ip = server_ip()?;
    let (mut create, mut present) = (Vec::new(), Vec::new());
    for host in [panel_host.to_string(), format!("*.{apps_domain}")] {
        let found = records(token, &zone_id, &host)?;
        if found.iter().any(|(kind, content)| kind == "A" && *content == ip) {
            present.push(host);
        } else if found.is_empty() {
            create.push(host);
        } else {
            let list: Vec<String> = found.iter().map(|(k, c)| format!("{k} {c}")).collect();
            return Err(format!(
                "{host} ya existe en Cloudflare ({}) y no apunta a {ip}. Cambialo o borralo alli y vuelve a revisar",
                list.join(", ")
            ));
        }
    }
    Ok(DnsPlan {
        zone_id,
        zone,
        ip,
        create,
        present,
    })
}

pub fn create_records(token: &str, plan: &DnsPlan) -> Result<(), String> {
    for host in &plan.create {
        let body = format!(
            "{{\"type\":\"A\",\"name\":\"{host}\",\"content\":\"{}\",\"ttl\":1,\"proxied\":false}}",
            plan.ip
        );
        call(
            token,
            "POST",
            &format!("/zones/{}/dns_records", plan.zone_id),
            Some(&body),
        )?;
        say(&format!("  registro DNS creado: {host} -> {}", plan.ip));
    }
    for host in &plan.present {
        say(&format!("  registro DNS ya existente: {host} -> {}", plan.ip));
    }
    Ok(())
}

/// Where the certificate of a host ends up.
pub fn cert_dir(panel_host: &str) -> String {
    format!("{CERT_ROOT}/live/{panel_host}")
}

fn certbot(extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = ["run", "--rm", "-v", &format!("{CERT_ROOT}:/etc/letsencrypt"), IMAGE]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend(extra.iter().map(|s| s.to_string()));
    args
}

/// Issues the certificate for the panel and every environment, and leaves its renewal scheduled.
pub fn issue_cert(token: &str, panel_host: &str, apps_domain: &str, email: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(CERT_ROOT).map_err(|e| format!("no se pudo crear {CERT_ROOT}: {e}"))?;
    fs::set_permissions(CERT_ROOT, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    // certbot reads the token from here, now and at every renewal.
    write_private(
        &Path::new(CERT_ROOT).join("cloudflare.ini"),
        &format!("dns_cloudflare_api_token = {token}\n"),
    )?;

    let wildcard = format!("*.{apps_domain}");
    let mut extra = vec![
        "certonly",
        "--dns-cloudflare",
        "--dns-cloudflare-credentials",
        "/etc/letsencrypt/cloudflare.ini",
        "--dns-cloudflare-propagation-seconds",
        "30",
        "--cert-name",
        panel_host,
        "-d",
        panel_host,
        "-d",
        &wildcard,
        "--non-interactive",
        "--agree-tos",
    ];
    if email.is_empty() {
        extra.push("--register-unsafely-without-email");
    } else {
        extra.extend(["--email", email]);
    }
    let args = certbot(&extra);
    show("docker", &args.iter().map(String::as_str).collect::<Vec<_>>())?;

    let renew = certbot(&["renew", "--quiet"]).join(" ");
    let job = format!(
        "# Creado por odoo-panel-install: renueva el certificado del panel.\n\
         17 3 * * * root docker {renew} && (nginx -s reload || systemctl reload nginx)\n"
    );
    if Path::new("/etc/cron.d").is_dir() {
        fs::write(CRON, job).map_err(|e| format!("no se pudo programar la renovacion: {e}"))?;
        say("  renovacion automatica programada (cada dia a las 03:17, solo renueva si falta poco)");
    } else {
        say(&format!(
            "  aviso: no hay /etc/cron.d; programa tu esta renovacion: docker {renew}"
        ));
    }
    Ok(())
}

pub fn remove_renewal() {
    fs::remove_file(CRON).ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_checked() {
        assert!(token_ok("abcDEF123_-abcDEF123_-abcDEF"));
        assert!(!token_ok("corto"));
        assert!(!token_ok("con espacios con espacios con espacios"));
        assert!(!token_ok("a\"b\nc-aaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    }

    #[test]
    fn answers_are_read() {
        let text =
            r#"{"result":[{"id":"z1","name":"a.com","type":"A","content":"1.2.3.4","note":"x\"y"}],"success":true}"#;
        assert_eq!(values(text, "id"), ["z1"]);
        assert_eq!(values(text, "type"), ["A"]);
        assert_eq!(values(text, "content"), ["1.2.3.4"]);
        assert_eq!(values(text, "note"), ["x\"y"]);
        assert!(values(text, "falta").is_empty());
    }

    #[test]
    fn config_values_are_escaped() {
        assert_eq!(quote(r#"{"a":"b\c"}"#), r#"{\"a\":\"b\\c\"}"#);
    }
}
