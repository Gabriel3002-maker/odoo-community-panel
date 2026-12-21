//! odoo-panel-install: installs, updates and removes the panel on a server that has Docker.

mod cloudflare;
mod dbbackup;
mod docker;
mod firewall;
mod plan;
mod web;

use plan::{Proxy, Secrets, Settings, Wanted, LOCAL_PORT, NETWORK, PROJECT, SSH_PORT};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, ToSocketAddrs},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};

const HELP: &str = "odoo-panel-install [asistente|instalar|actualizar|desinstalar|crear-usuario] [opciones]

  (sin nada)         abre el asistente: una pagina web temporal para configurar e instalar
  --puerto N         puerto del asistente (8765)
  --local            el asistente solo escucha en 127.0.0.1 (para usarlo con un tunel SSH)

  --dominio D        panel en panel.D y entornos en *.odoo.D
  --panel HOST       direccion del panel (si quieres otra)
  --entornos DOM     dominio de los entornos (si quieres otro)
  --email CORREO     usuario administrador y avisos de Let's Encrypt
  --proxy P          traefik | nginx (por defecto se detecta)
  --cert CARPETA     fullchain.pem y privkey.pem para nginx
  --sin-https        solo para pruebas
  --cloudflare       crea el DNS y el certificado con un token de Cloudflare (variable CLOUDFLARE_API_TOKEN)
  --imagenes FICHERO carga las imagenes desde un .tar (docker save)
  --backend IMAGEN   imagen del backend
  --web IMAGEN       imagen del panel web
  --carpeta DIR      donde se guarda la instalacion (/opt/odoo-panel)
  --simular          dice que haria, sin cambiar nada
  --borrar-datos     al desinstalar, borra tambien la base del panel

La contrasena del administrador se genera sola y se muestra en la terminal; para elegirla, usa la variable ADMIN_PASSWORD.";

pub(crate) struct Args {
    command: String,
    wanted: Wanted,
    dir: PathBuf,
    images: Option<String>,
    simulate: bool,
    delete_data: bool,
    port: u16,
    local_only: bool,
    /// Never printed or logged; the command line only says to read it from the environment.
    cloudflare_token: Option<String>,
}

impl Args {
    pub(crate) fn new(wanted: Wanted, images: Option<String>) -> Self {
        Args {
            command: "instalar".into(),
            wanted,
            dir: "/opt/odoo-panel".into(),
            images,
            simulate: false,
            delete_data: false,
            port: 8765,
            local_only: false,
            cloudflare_token: None,
        }
    }
}

fn parse_args(mut raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::new(Wanted::default(), None);
    args.command = "asistente".into();
    let (mut first, mut named, mut assistant_option) = (true, false, false);
    while let Some(a) = raw.next() {
        let mut value = || raw.next().ok_or(format!("{a} necesita un valor"));
        match a.as_str() {
            "asistente" | "instalar" | "actualizar" | "desinstalar" | "crear-usuario" if first => {
                args.command = a.clone();
                named = true;
            }
            "--dominio" => args.wanted.domain = Some(value()?),
            "--panel" => args.wanted.panel_host = Some(value()?),
            "--entornos" => args.wanted.apps_domain = Some(value()?),
            "--email" => args.wanted.email = Some(value()?),
            "--proxy" => {
                args.wanted.proxy = Some(match value()?.as_str() {
                    "traefik" => Proxy::Traefik,
                    "nginx" => Proxy::Nginx,
                    other => return Err(format!("proxy desconocido: {other}")),
                })
            }
            "--cert" => args.wanted.cert_dir = Some(value()?),
            "--sin-https" => args.wanted.https = Some(false),
            "--cloudflare" => {
                args.cloudflare_token = Some(
                    std::env::var("CLOUDFLARE_API_TOKEN")
                        .ok()
                        .filter(|t| !t.is_empty())
                        .ok_or("--cloudflare lee el token de la variable CLOUDFLARE_API_TOKEN")?,
                )
            }
            "--imagenes" => args.images = Some(value()?),
            "--backend" => args.wanted.backend_image = Some(value()?),
            "--web" => args.wanted.web_image = Some(value()?),
            "--carpeta" => args.dir = value()?.into(),
            "--puerto" => {
                args.port = value()?.parse().map_err(|_| "puerto no valido".to_string())?;
                assistant_option = true;
            }
            "--local" => {
                args.local_only = true;
                assistant_option = true;
            }
            "--simular" => args.simulate = true,
            "--borrar-datos" => args.delete_data = true,
            "-h" | "--help" | "--ayuda" => args.command = "ayuda".into(),
            other => return Err(format!("opcion desconocida: {other}\n\n{HELP}")),
        }
        first = false;
    }
    // Options without a command mean an installation, as before the assistant existed.
    if args.command == "asistente" && !named && !first && !assistant_option {
        args.command = "instalar".into();
    }
    Ok(args)
}

/// Everything the installer says, kept for the assistant's page.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn say(msg: &str) {
    println!("{msg}");
    let mut log = LOG.lock().unwrap();
    for line in msg.lines() {
        log.push(line.to_string());
    }
    let extra = log.len().saturating_sub(5000);
    log.drain(..extra);
}

macro_rules! say {
    ($($arg:tt)*) => { say(&format!($($arg)*)) };
}

pub(crate) fn clear_log() {
    LOG.lock().unwrap().clear();
}

/// Lines of the log from `from` on, and the new end.
pub(crate) fn log_since(from: usize) -> (Vec<String>, usize) {
    let log = LOG.lock().unwrap();
    (log.iter().skip(from).cloned().collect(), log.len())
}

/// Runs a program and returns its output; the error carries what it printed.
pub(crate) fn output(program: &str, args: &[&str], input: Option<&str>) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar {program}: {e}"))?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    let done = child.wait_with_output().map_err(|e| e.to_string())?;
    if done.status.success() {
        Ok(String::from_utf8_lossy(&done.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&done.stderr);
        let out = String::from_utf8_lossy(&done.stdout);
        Err(format!(
            "{program} {}: {}",
            args.join(" "),
            format!("{out}{err}").trim()
        ))
    }
}

/// Runs a program showing its output as it comes, for the slow steps.
pub(crate) fn show(program: &str, args: &[&str]) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar {program}: {e}"))?;
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let copy = |stream: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                say(&format!("  {line}"));
            }
        })
    };
    let (a, b) = (copy(Box::new(out)), copy(Box::new(err)));
    a.join().ok();
    b.join().ok();
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("fallo: {program} {}", args.join(" ")))
    }
}

struct Install {
    dir: PathBuf,
}

impl Install {
    fn env_path(&self) -> PathBuf {
        self.dir.join(".env")
    }

    fn saved(&self) -> BTreeMap<String, String> {
        fs::read_to_string(self.env_path())
            .map(|t| plan::parse_env(&t))
            .unwrap_or_default()
    }

    fn compose(&self, args: &[&str], input: Option<&str>) -> Result<String, String> {
        let file = self.dir.join("docker-compose.yml").display().to_string();
        let env = self.env_path().display().to_string();
        let base = ["compose", "--env-file", &env, "-f", &file];
        output("docker", &[&base[..], args].concat(), input)
    }

    fn proxy_running(&self) -> bool {
        self.dir.join("docker-compose.yml").exists()
            && self
                .compose(&["ps", "-q", "--status", "running", "proxy"], None)
                .is_ok_and(|id| !id.is_empty())
    }
}

pub(crate) fn nginx_present() -> bool {
    Path::new("/etc/nginx/nginx.conf").exists() && output("nginx", &["-v"], None).is_ok()
}

/// (site file, link that enables it)
fn nginx_paths() -> (PathBuf, Option<PathBuf>) {
    if Path::new("/etc/nginx/sites-available").is_dir() && Path::new("/etc/nginx/sites-enabled").is_dir() {
        (
            "/etc/nginx/sites-available/odoo-panel".into(),
            Some("/etc/nginx/sites-enabled/odoo-panel".into()),
        )
    } else {
        ("/etc/nginx/conf.d/odoo-panel.conf".into(), None)
    }
}

fn reload_nginx() -> Result<(), String> {
    output("nginx", &["-s", "reload"], None)
        .or_else(|_| output("systemctl", &["reload", "nginx"], None))
        .map(|_| ())
}

/// Adds the site and reloads. If nginx rejects the configuration, our file is taken back out.
fn install_site(content: &str) -> Result<(), String> {
    let (site, link) = nginx_paths();
    let before = fs::read_to_string(&site).ok();
    fs::write(&site, content).map_err(|e| format!("no se pudo escribir {}: {e}", site.display()))?;
    if let Some(link) = &link {
        if fs::symlink_metadata(link).is_err() {
            std::os::unix::fs::symlink(&site, link).map_err(|e| format!("no se pudo activar el sitio: {e}"))?;
        }
    }
    if let Err(e) = output("nginx", &["-t"], None) {
        match before {
            Some(old) => fs::write(&site, old).ok(),
            None => {
                if let Some(link) = &link {
                    fs::remove_file(link).ok();
                }
                fs::remove_file(&site).ok()
            }
        };
        return Err(format!("nginx rechazo la configuracion y se deshizo el cambio: {e}"));
    }
    reload_nginx()
}

pub(crate) fn random(len: usize) -> Result<String, String> {
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
    let limit = 256 - 256 % CHARS.len();
    let mut source = fs::File::open("/dev/urandom").map_err(|e| e.to_string())?;
    let mut out = String::new();
    let mut byte = [0u8];
    while out.len() < len {
        source.read_exact(&mut byte).map_err(|e| e.to_string())?;
        if (byte[0] as usize) < limit {
            out.push(CHARS[byte[0] as usize % CHARS.len()] as char);
        }
    }
    Ok(out)
}

fn free_gb(path: &str) -> Option<u64> {
    let out = output("df", &["-Pk", path], None).ok()?;
    Some(out.lines().last()?.split_whitespace().nth(3)?.parse::<u64>().ok()? / 1024 / 1024)
}

fn memory_gb() -> Option<f64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let kb: f64 = info
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kb / 1024.0 / 1024.0)
}

fn port_free(port: u16) -> bool {
    TcpListener::bind(("0.0.0.0", port)).is_ok()
}

/// What the installation will do by itself, so that it not being done yet is no problem.
#[derive(Clone, Copy, Default)]
struct Auto {
    /// The certificate is issued during the installation.
    cert: bool,
    /// The DNS records are created during the installation.
    dns: bool,
}

/// What looking at the server found. Problems stop the installation; warnings do not.
#[derive(Default)]
struct Findings {
    problems: Vec<String>,
    warnings: Vec<String>,
    /// Docker is missing and will be installed first.
    install_docker: bool,
}

fn check(install: &Install, s: &Settings, loading_images: bool, auto: Auto) -> Findings {
    let mut found = Findings::default();
    if output("id", &["-u"], None).is_ok_and(|id| id != "0") {
        found.problems.push("ejecutalo como root (o con sudo)".into());
    }
    let docker_ready = docker::ready();
    if !docker_ready {
        match docker::installable() {
            Ok(()) => found.install_docker = true,
            Err(why) => {
                found.problems.push(format!(
                    "Docker no esta instalado y no se puede instalar solo: {why}. Instalalo: curl -fsSL https://get.docker.com | sh"
                ));
                return found;
            }
        }
    }
    let Findings { problems, warnings, .. } = &mut found;
    match memory_gb() {
        Some(gb) if gb < 1.8 => problems.push(format!("solo {gb:.1} GB de RAM; hacen falta 2 GB")),
        Some(gb) if gb < 3.8 => warnings.push(format!("{gb:.1} GB de RAM: alcanza para muy pocos entornos")),
        _ => {}
    }
    let root = if docker_ready {
        output("docker", &["info", "-f", "{{.DockerRootDir}}"], None).unwrap_or_else(|_| "/var/lib/docker".into())
    } else {
        "/var/lib".into()
    };
    match free_gb(&root) {
        Some(gb) if gb < 4 => problems.push(format!("solo {gb} GB libres en {root}; hacen falta al menos 4 GB")),
        Some(gb) if gb < 15 => warnings.push(format!(
            "{gb} GB libres en {root}: cada entorno de Odoo y sus respaldos ocupan varios"
        )),
        _ => {}
    }
    if !install.proxy_running() {
        match s.proxy {
            Proxy::Traefik => {
                let ports: &[u16] = if s.https { &[80, 443] } else { &[80] };
                for p in ports.iter().filter(|p| !port_free(**p)) {
                    problems.push(format!(
                        "el puerto {p} esta ocupado. Si es por nginx, elige nginx como proxy"
                    ));
                }
            }
            Proxy::Nginx => {
                if !port_free(LOCAL_PORT) {
                    problems.push(format!("el puerto {LOCAL_PORT} esta ocupado"));
                }
            }
        }
        if !port_free(SSH_PORT) {
            problems.push(format!(
                "el puerto {SSH_PORT} (acceso SSH a los contenedores) esta ocupado por otro servicio"
            ));
        }
    }
    if s.proxy == Proxy::Nginx {
        if !nginx_present() {
            problems.push("no encuentro nginx en este servidor".into());
        }
        if s.https && !auto.cert && !Path::new(&s.cert_dir).join("fullchain.pem").exists() {
            problems.push(format!(
                "falta el certificado en {cert}. Se necesita uno para {panel} y *.{apps}. Lo mas facil: pega un token de \
                 Cloudflare y se crea solo. O a mano, por ejemplo:\n      \
                 certbot certonly --manual --preferred-challenges dns --cert-name {panel} -d {panel} -d '*.{apps}'\n      \
                 (con Cloudflare: --dns-cloudflare en vez de --manual, y se renueva solo)",
                cert = s.cert_dir,
                panel = s.panel_host,
                apps = s.apps_domain
            ));
        }
    }
    // Without Docker there is nothing to ask about the images; they are loaded or pulled after it.
    if !loading_images && docker_ready {
        for image in [&s.backend_image, &s.web_image] {
            let here = output("docker", &["image", "inspect", image], None).is_ok();
            if !here && output("docker", &["manifest", "inspect", image], None).is_err() {
                problems.push(format!("no encuentro la imagen {image}; publicala o usa --imagenes"));
            }
        }
    }
    let resolves = |host: &str| (host, 443).to_socket_addrs().is_ok_and(|mut a| a.next().is_some());
    for host in [s.panel_host.clone(), format!("prueba.{}", s.apps_domain)] {
        if !auto.dns && !resolves(&host) {
            warnings.push(format!("{host} todavia no apunta a ninguna IP: crea el registro DNS"));
        }
    }
    found
}

pub(crate) fn write_private(path: &Path, content: &str) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("no se pudo escribir {}: {e}", path.display()))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    file.write_all(content.as_bytes()).map_err(|e| e.to_string())
}

/// Creates the administrator, or with `only_first = false` also resets a password. A generated
/// password is only written to the terminal, never to the assistant's page.
fn create_user(install: &Install, email: &str, only_first: bool) -> Result<(), String> {
    let (password, chosen) = match std::env::var("ADMIN_PASSWORD") {
        Ok(p) if !p.is_empty() => (p, true),
        _ => (random(20)?, false),
    };
    let mut args = vec!["exec", "-T", "backend", "odoo-community-backend", "create-user", email];
    if only_first {
        args.push("--only-first");
    }
    let done = install.compose(&args, Some(&format!("{password}\n")))?;
    say!("Usuario {email}: {done}");
    if !chosen && !done.starts_with("ya hay") {
        println!("\n  Contrasena: {password}\n  Guardala ahora: no se vuelve a mostrar.\n");
        LOG.lock()
            .unwrap()
            .push("La contrasena del administrador se muestra en la terminal del servidor.".into());
    }
    Ok(())
}

pub(crate) struct Review {
    pub settings: Settings,
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
    /// DNS records to create, when a Cloudflare token was given.
    pub dns: Option<cloudflare::DnsPlan>,
    /// The certificate is issued during the installation.
    pub auto_cert: bool,
    /// Docker is missing and is installed first.
    pub install_docker: bool,
}

/// What would be installed and what stands in the way. Nothing is changed, not even in Cloudflare.
pub(crate) fn review(args: &Args, update: bool) -> Result<Review, String> {
    let install = Install { dir: args.dir.clone() };
    let saved = install.saved();
    if update && saved.is_empty() {
        return Err(format!("no hay ninguna instalacion en {}", args.dir.display()));
    }
    let mut settings = Settings::resolve(&args.wanted, &saved, nginx_present())?;
    let has_cert = |s: &Settings| Path::new(&s.cert_dir).join("fullchain.pem").exists();
    let mut auto_cert = false;
    let mut dns = None;
    let mut cloudflare_problem = None;
    if let Some(token) = &args.cloudflare_token {
        // Without a folder of its own choosing, a certificate made here lives in our own place.
        let chosen = args.wanted.cert_dir.is_some() || saved.contains_key("CERT_DIR");
        if settings.proxy == Proxy::Nginx && settings.https && !chosen && !has_cert(&settings) {
            settings.cert_dir = cloudflare::cert_dir(&settings.panel_host);
        }
        auto_cert = settings.proxy == Proxy::Nginx
            && settings.https
            && !has_cert(&settings)
            && settings.cert_dir == cloudflare::cert_dir(&settings.panel_host);
        match cloudflare::plan(token, &settings.panel_host, &settings.apps_domain) {
            Ok(plan) => dns = Some(plan),
            Err(e) => cloudflare_problem = Some(e),
        }
    }
    let auto = Auto {
        cert: auto_cert,
        dns: dns.is_some(),
    };
    let Findings {
        mut problems,
        warnings,
        install_docker,
    } = check(&install, &settings, args.images.is_some(), auto);
    problems.extend(cloudflare_problem);
    Ok(Review {
        settings,
        problems,
        warnings,
        dns,
        auto_cert,
        install_docker,
    })
}

pub(crate) fn plan_lines(r: &Review, args: &Args) -> Vec<String> {
    let s = &r.settings;
    let proxy = match s.proxy {
        Proxy::Traefik => "Traefik en los puertos 80 y 443, con certificados de Let's Encrypt".to_string(),
        Proxy::Nginx => format!(
            "tu nginx, con un sitio nuevo en {}; Traefik solo en 127.0.0.1:{LOCAL_PORT}",
            nginx_paths().0.display()
        ),
    };
    let mut lines = vec![
        format!("panel:    {}", s.panel_url()),
        format!("entornos: {}://<nombre>.{}", s.scheme(), s.apps_domain),
        format!("proxy:    {proxy}"),
        format!("ficheros: {}/docker-compose.yml y .env", args.dir.display()),
        format!("red:      {NETWORK}; contenedores del proyecto {PROJECT}"),
    ];
    if r.install_docker {
        lines.push("Docker:   no esta instalado: se instala primero con el script oficial de get.docker.com".into());
    }
    if let Some(d) = &r.dns {
        if !d.create.is_empty() {
            lines.push(format!(
                "DNS:      se crean en Cloudflare ({}): {} -> {}",
                d.zone,
                d.create.join(", "),
                d.ip
            ));
        }
        if !d.present.is_empty() {
            lines.push(format!(
                "DNS:      ya apuntan a este servidor: {}",
                d.present.join(", ")
            ));
        }
    }
    if r.auto_cert {
        lines.push(format!(
            "HTTPS:    se pide a Let's Encrypt un certificado para {} y *.{} (por DNS de Cloudflare), en {}, y se renueva solo",
            s.panel_host, s.apps_domain, s.cert_dir
        ));
    }
    lines
}

pub(crate) fn install(args: &Args, update: bool) -> Result<(), String> {
    say("== Revisando el servidor");
    let reviewed = review(args, update)?;
    for w in &reviewed.warnings {
        say!("  aviso: {w}");
    }
    for p in &reviewed.problems {
        say!("  ERROR: {p}");
    }
    say("\n== Que se va a hacer");
    for line in plan_lines(&reviewed, args) {
        say!("  {line}");
    }
    if !reviewed.problems.is_empty() {
        return Err("corrige los errores y vuelve a ejecutarlo; no se cambio nada".into());
    }
    if args.simulate {
        say("\nSimulacion: no se cambio nada.");
        return Ok(());
    }
    let s = &reviewed.settings;

    if reviewed.install_docker {
        say("\n== Instalando Docker");
        docker::install()?;
    }
    if let Some(token) = &args.cloudflare_token {
        say("\n== Cloudflare");
        if let Some(dns) = &reviewed.dns {
            cloudflare::create_records(token, dns)?;
        }
        if reviewed.auto_cert {
            say("  pidiendo el certificado (tarda un par de minutos)...");
            cloudflare::issue_cert(token, &s.panel_host, &s.apps_domain, &s.email)?;
        }
    }

    let install = Install { dir: args.dir.clone() };
    let saved = install.saved();
    say("\n== Instalando");
    fs::create_dir_all(&args.dir).map_err(|e| format!("no se pudo crear {}: {e}", args.dir.display()))?;
    // Secrets are made once: an update must not lose access to the database.
    let secrets = Secrets {
        db_password: match saved.get("DB_PASSWORD") {
            Some(v) => v.clone(),
            None => random(32)?,
        },
        jwt_secret: match saved.get("JWT_SECRET") {
            Some(v) => v.clone(),
            None => random(48)?,
        },
    };
    write_private(&install.env_path(), &s.env_file(&secrets))?;
    fs::write(args.dir.join("docker-compose.yml"), s.compose_file()).map_err(|e| e.to_string())?;

    if let Some(tar) = &args.images {
        show("docker", &["load", "-i", tar])?;
    } else if update {
        for image in [&s.backend_image, &s.web_image] {
            // An image built here has nowhere to be pulled from.
            if show("docker", &["pull", image]).is_err()
                && output("docker", &["image", "inspect", image], None).is_err()
            {
                return Err(format!("no se pudo descargar {image}"));
            }
        }
    }
    if output("docker", &["network", "inspect", NETWORK], None).is_err() {
        output("docker", &["network", "create", NETWORK], None)?;
    }
    let file = args.dir.join("docker-compose.yml").display().to_string();
    let env = install.env_path().display().to_string();
    show(
        "docker",
        &[
            "compose",
            "--env-file",
            &env,
            "-f",
            &file,
            "up",
            "-d",
            "--remove-orphans",
        ],
    )?;

    say("\n== Esperando a que el panel responda");
    let healthy = (0..60).any(|_| {
        std::thread::sleep(Duration::from_secs(2));
        install
            .compose(
                &["exec", "-T", "web", "wget", "-qO-", "http://backend:8081/health"],
                None,
            )
            .is_ok()
    });
    if !healthy {
        let logs = install
            .compose(&["logs", "--tail", "30", "backend"], None)
            .unwrap_or_default();
        return Err(format!("el backend no responde:\n{logs}"));
    }

    if s.proxy == Proxy::Nginx {
        say("== Anadiendo el sitio a nginx");
        install_site(&s.nginx_site())?;
    }
    if !s.email.is_empty() {
        create_user(&install, &s.email, true)?;
    } else {
        say("Crea tu usuario con: odoo-panel-install crear-usuario --email tu@correo.com");
    }
    dbbackup::schedule(&args.dir);
    firewall::protect_host();
    say!("\nListo: {}", s.panel_url());
    Ok(())
}

fn uninstall(args: &Args) -> Result<(), String> {
    let install = Install { dir: args.dir.clone() };
    let saved = install.saved();
    if saved.is_empty() {
        return Err(format!("no hay ninguna instalacion en {}", args.dir.display()));
    }
    let (site, link) = nginx_paths();
    let has_site = saved.get("PROXY").is_some_and(|p| p == "nginx") && site.exists();
    say("Se detienen y eliminan los contenedores del panel.");
    if has_site {
        say!("Se quita el sitio {} de nginx.", site.display());
    }
    say(if args.delete_data {
        "Se BORRA la base de datos del panel."
    } else {
        "La base de datos del panel se conserva."
    });
    say("Los entornos de Odoo y sus datos no se tocan.");
    if args.simulate {
        say("\nSimulacion: no se cambio nada.");
        return Ok(());
    }
    let mut down = vec!["down"];
    if args.delete_data {
        down.push("-v");
    }
    install.compose(&down, None)?;
    if has_site {
        if let Some(link) = link {
            fs::remove_file(link).ok();
        }
        fs::remove_file(&site).map_err(|e| e.to_string())?;
        reload_nginx()?;
    }
    if args.delete_data {
        fs::remove_dir_all(&args.dir).map_err(|e| e.to_string())?;
    }
    dbbackup::unschedule();
    if Path::new(cloudflare::CERT_ROOT).exists() {
        cloudflare::remove_renewal();
        say!(
            "Se quito la renovacion automatica; el certificado y el token siguen en {}.",
            cloudflare::CERT_ROOT
        );
    }
    let left = output(
        "docker",
        &[
            "ps",
            "-a",
            "--filter",
            "label=odoo-community.instance",
            "--format",
            "{{.Names}}",
        ],
        None,
    )?;
    if !left.is_empty() {
        say!("Siguen ahi estos entornos:\n{left}");
    }
    say("Desinstalado.");
    Ok(())
}

fn run() -> Result<(), String> {
    let args = parse_args(std::env::args().skip(1))?;
    match args.command.as_str() {
        "asistente" => web::run(
            args.port,
            args.local_only,
            args.dir.clone(),
            args.images.clone(),
            args.wanted.clone(),
        ),
        "instalar" => install(&args, false),
        "actualizar" => install(&args, true),
        "desinstalar" => uninstall(&args),
        "crear-usuario" => {
            let email = args.wanted.email.clone().ok_or("falta --email")?;
            create_user(&Install { dir: args.dir.clone() }, &email, false)
        }
        _ => {
            println!("{HELP}");
            Ok(())
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("\nError: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let parse = |line: &str| parse_args(line.split_whitespace().map(String::from));
        let a = parse("actualizar --proxy nginx --sin-https --simular").unwrap();
        assert_eq!(
            (a.command.as_str(), a.wanted.proxy, a.wanted.https, a.simulate),
            ("actualizar", Some(Proxy::Nginx), Some(false), true)
        );
        assert!(parse("--dominio").is_err());
        assert!(parse("--borra-todo").is_err());
        // Nothing at all opens the assistant; options alone keep meaning an installation.
        assert_eq!(parse("").unwrap().command, "asistente");
        assert_eq!(parse("--puerto 9000 --local").unwrap().command, "asistente");
        assert_eq!(parse("asistente").unwrap().command, "asistente");
        assert_eq!(parse("--dominio a.com --email x@y.com").unwrap().command, "instalar");
    }

    #[test]
    fn secrets_are_long_and_different() {
        let (a, b) = (random(48).unwrap(), random(48).unwrap());
        assert_eq!(a.len(), 48);
        assert_ne!(a, b);
    }
}
