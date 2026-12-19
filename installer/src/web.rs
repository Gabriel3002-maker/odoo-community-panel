//! The setup assistant: a small web page, open only while installing, where the domain and the
//! options are chosen, the server is reviewed and the installation is followed. Standard library
//! only, like the rest of the installer.

use crate::{clear_log, install, log_since, nginx_present, plan::Wanted, plan_lines, random, review, say, Args};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_REQUEST: usize = 16 * 1024;
const IDLE_LIMIT: Duration = Duration::from_secs(30 * 60);
const CLOSE_AFTER_DONE: Duration = Duration::from_secs(25);
const PAGE: &str = include_str!("assistant.html");

#[derive(Default)]
struct Job {
    /// "" | running | done | failed
    state: &'static str,
    error: String,
    url: String,
    finished: Option<Instant>,
}

struct State {
    token: String,
    dir: PathBuf,
    images: Option<String>,
    defaults: Wanted,
    job: Mutex<Job>,
    touched: Mutex<Instant>,
}

struct Request {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

/// `defaults` are the options given on the command line; they come filled in on the page.
pub fn run(port: u16, local_only: bool, dir: PathBuf, images: Option<String>, defaults: Wanted) -> Result<(), String> {
    let token = random(24)?;
    let host = if local_only { "127.0.0.1" } else { "0.0.0.0" };
    let listener = TcpListener::bind((host, port)).map_err(|e| format!("no se pudo abrir el puerto {port}: {e}"))?;
    let shown = if local_only {
        "127.0.0.1".to_string()
    } else {
        public_ip()
    };
    println!("\nAsistente de instalacion abierto. Entra desde tu navegador:\n\n    http://{shown}:{port}/{token}/\n");
    println!("Esa direccion es secreta: quien la tenga puede instalar en este servidor.");
    if !local_only {
        println!("Va por HTTP sin cifrar, asi que no se piden claves en ella; la contrasena del");
        println!("administrador solo se muestra aqui, en la terminal. Si el cortafuegos bloquea el puerto:");
        println!("    ufw allow {port}/tcp      (y al terminar: ufw delete allow {port}/tcp)");
    } else {
        println!("Desde tu PC: ssh -L {port}:127.0.0.1:{port} usuario@servidor");
    }
    println!("Se cierra solo al terminar, o tras 30 minutos sin usarse. Ctrl+C para cerrarlo ya.\n");

    let state = Arc::new(State {
        token,
        dir,
        images,
        defaults,
        job: Mutex::new(Job::default()),
        touched: Mutex::new(Instant::now()),
    });
    let watcher = state.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let job = watcher.job.lock().unwrap();
        if job.state == "done" && job.finished.is_some_and(|t| t.elapsed() > CLOSE_AFTER_DONE) {
            println!("Instalacion terminada; el asistente se cierra.");
            std::process::exit(0);
        }
        if job.state != "running" && watcher.touched.lock().unwrap().elapsed() > IDLE_LIMIT {
            println!("Nadie uso el asistente en 30 minutos; se cierra.");
            std::process::exit(1);
        }
    });

    for stream in listener.incoming().flatten() {
        let state = state.clone();
        std::thread::spawn(move || handle(stream, state));
    }
    Ok(())
}

/// The address of the interface that reaches the internet; nothing is sent.
fn public_ip() -> String {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("8.8.8.8:80").and_then(|_| s.local_addr()))
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "IP-DEL-SERVIDOR".into())
}

fn read_request(stream: &mut impl Read) -> Result<Request, String> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if data.len() > MAX_REQUEST {
            return Err("peticion demasiado grande".into());
        }
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("conexion cerrada".into());
        }
        data.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let (method, target) = (
        first.next().unwrap_or("").to_string(),
        first.next().unwrap_or("").to_string(),
    );
    let length = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_REQUEST {
        return Err("peticion demasiado grande".into());
    }
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("conexion cerrada".into());
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    let (path, query) = target
        .split_once('?')
        .map_or((target.clone(), String::new()), |(p, q)| (p.to_string(), q.to_string()));
    Ok(Request {
        method,
        path,
        query,
        body,
    })
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Frame-Options: DENY\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).ok();
    stream.write_all(body.as_bytes()).ok();
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn handle(mut stream: TcpStream, st: Arc<State>) {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let Ok(req) = read_request(&mut stream) else { return };
    // Anything without the secret looks like a page that does not exist.
    let mut parts = req.path.trim_start_matches('/').splitn(2, '/');
    let (first, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if !same(first, &st.token) {
        return respond(&mut stream, "404 Not Found", "text/plain", "no encontrado");
    }
    *st.touched.lock().unwrap() = Instant::now();
    match (req.method.as_str(), rest) {
        ("GET", "") => respond(&mut stream, "200 OK", "text/html", PAGE),
        ("GET", "info") => respond(&mut stream, "200 OK", "application/json", &info(&st.defaults)),
        ("GET", "estado") => respond(&mut stream, "200 OK", "application/json", &status(&st, &req.query)),
        ("POST", "revisar") => respond(&mut stream, "200 OK", "application/json", &check(&st, &req.body)),
        ("POST", "instalar") => {
            let (code, body) = start(&st, &req.body);
            respond(&mut stream, code, "application/json", &body);
        }
        _ => respond(&mut stream, "404 Not Found", "text/plain", "no encontrado"),
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form(text: &str) -> HashMap<String, String> {
    text.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (percent_decode(k), percent_decode(v).trim().to_string()))
        .collect()
}

fn args_from(fields: &HashMap<String, String>, st: &State) -> Args {
    use crate::plan::Proxy;
    let get = |k: &str| fields.get(k).filter(|v| !v.is_empty()).cloned();
    let wanted = Wanted {
        domain: get("dominio").map(|d| d.to_lowercase()),
        panel_host: get("panel").map(|d| d.to_lowercase()),
        apps_domain: get("entornos").map(|d| d.to_lowercase()),
        proxy: match fields.get("proxy").map(String::as_str) {
            Some("nginx") => Some(Proxy::Nginx),
            Some("traefik") => Some(Proxy::Traefik),
            _ => None,
        },
        https: Some(fields.contains_key("https")),
        email: get("email"),
        backend_image: get("backend"),
        web_image: get("web"),
        cert_dir: get("cert"),
    };
    let mut args = Args::new(wanted, st.images.clone());
    args.dir = st.dir.clone();
    args.cloudflare_token = get("cloudflare");
    args
}

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|i| json_str(i)).collect::<Vec<_>>().join(","))
}

/// What the page shows before anything is typed.
fn info(defaults: &Wanted) -> String {
    let certs: Vec<String> = fs::read_dir("/etc/letsencrypt/live")
        .map(|d| {
            d.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let field =
        |name: &str, value: &Option<String>| format!("{}:{}", json_str(name), json_str(value.as_deref().unwrap_or("")));
    let filled = [
        field("dominio", &defaults.domain),
        field("email", &defaults.email),
        field("panel", &defaults.panel_host),
        field("entornos", &defaults.apps_domain),
        field("cert", &defaults.cert_dir),
        field("backend", &defaults.backend_image),
        field("web", &defaults.web_image),
    ];
    format!(
        "{{\"nginx\":{},\"certs\":{},\"ip\":{},\"defaults\":{{{}}}}}",
        nginx_present(),
        json_list(&certs),
        json_str(&public_ip()),
        filled.join(",")
    )
}

fn check(st: &State, body: &[u8]) -> String {
    let args = args_from(&form(&String::from_utf8_lossy(body)), st);
    match review(&args, false) {
        Ok(r) => format!(
            "{{\"ok\":{},\"problems\":{},\"warnings\":{},\"plan\":{}}}",
            r.problems.is_empty(),
            json_list(&r.problems),
            json_list(&r.warnings),
            json_list(&plan_lines(&r, &args))
        ),
        Err(e) => format!("{{\"error\":{}}}", json_str(&e)),
    }
}

fn status(st: &State, query: &str) -> String {
    let from = form(query).get("desde").and_then(|v| v.parse().ok()).unwrap_or(0);
    let (lines, next) = log_since(from);
    let job = st.job.lock().unwrap();
    format!(
        "{{\"state\":{},\"error\":{},\"url\":{},\"lines\":{},\"next\":{}}}",
        json_str(job.state),
        json_str(&job.error),
        json_str(&job.url),
        json_list(&lines),
        next
    )
}

fn start(st: &Arc<State>, body: &[u8]) -> (&'static str, String) {
    let mut job = st.job.lock().unwrap();
    if job.state == "running" || job.state == "done" {
        return (
            "409 Conflict",
            "{\"error\":\"ya hay una instalacion en marcha\"}".into(),
        );
    }
    let args = args_from(&form(&String::from_utf8_lossy(body)), st);
    if args.wanted.email.is_none() {
        return (
            "400 Bad Request",
            "{\"error\":\"falta el correo del administrador\"}".into(),
        );
    }
    let url = match review(&args, false) {
        Ok(r) if r.problems.is_empty() => r.settings.panel_url(),
        Ok(_) => {
            return (
                "400 Bad Request",
                "{\"error\":\"corrige los errores de la revision\"}".into(),
            )
        }
        Err(e) => return ("400 Bad Request", format!("{{\"error\":{}}}", json_str(&e))),
    };
    clear_log();
    job.state = "running";
    job.error.clear();
    job.url = url;
    drop(job);
    let state = st.clone();
    std::thread::spawn(move || {
        let result = install(&args, false);
        let mut job = state.job.lock().unwrap();
        match result {
            Ok(()) => job.state = "done",
            Err(e) => {
                say(&format!("ERROR: {e}"));
                job.state = "failed";
                job.error = e;
            }
        }
        job.finished = Some(Instant::now());
    });
    ("200 OK", "{\"started\":true}".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_are_decoded() {
        let f = form("dominio=ejemplo.com&email=yo%40ejemplo.com&cert=%2Fetc%2Fletsencrypt&nota=a+b&https=on");
        assert_eq!(f["email"], "yo@ejemplo.com");
        assert_eq!(f["cert"], "/etc/letsencrypt");
        assert_eq!(f["nota"], "a b");
        assert!(f.contains_key("https"));
        // A broken escape must not panic.
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
    }

    #[test]
    fn json_is_escaped() {
        assert_eq!(json_str("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(json_list(&["x".into(), "</script>".into()]), "[\"x\",\"</script>\"]");
    }

    #[test]
    fn requests_are_read_with_their_body() {
        let raw = b"POST /abc/revisar?x=1 HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhelloEXTRA";
        let req = read_request(&mut &raw[..]).unwrap();
        assert_eq!(
            (req.method.as_str(), req.path.as_str(), req.query.as_str()),
            ("POST", "/abc/revisar", "x=1")
        );
        assert_eq!(req.body, b"hello");
        let huge = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_REQUEST + 1);
        assert!(read_request(&mut huge.as_bytes()).is_err());
    }

    #[test]
    fn the_secret_must_match_exactly() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
        assert!(!same("", "x"));
    }
}
