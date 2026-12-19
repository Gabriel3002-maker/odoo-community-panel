// The cloud storage services of the backups form. `type` and the field keys are rclone's; the
// server only accepts the ones listed in backend/src/offsite.rs.

export interface Field {
  key: string;
  label: string;
  secret?: boolean;
  optional?: boolean;
  /** Text area for long values. */
  rows?: number;
}

export interface Service {
  type: string;
  name: string;
  fields: Field[];
  /** Sent with every configuration of this service. */
  fixed?: Record<string, string>;
  /** Signs in through the browser with `rclone authorize`, which prints a token. */
  authorize?: boolean;
  /** The user pastes the whole block that `rclone config` shows. */
  paste?: boolean;
  help?: string;
  folderLabel?: string;
}

const TOKEN: Field = { key: "token", label: "Token", rows: 3 };
const USER: Field = { key: "user", label: "Usuario" };
const PASS: Field = { key: "pass", label: "Contrasena", secret: true };
const HOST: Field = { key: "host", label: "Servidor (host o IP)" };

export const SERVICES: Service[] = [
  {
    type: "drive",
    name: "Google Drive",
    authorize: true,
    fields: [{ key: "client_id", label: "Client ID" }, { key: "client_secret", label: "Client secret", secret: true }, TOKEN],
  },
  { type: "onedrive", name: "OneDrive", paste: true, fields: [{ key: "section", label: "Configuracion", rows: 6 }] },
  { type: "dropbox", name: "Dropbox", authorize: true, fields: [TOKEN] },
  { type: "box", name: "Box", authorize: true, fields: [TOKEN] },
  {
    type: "pcloud",
    name: "pCloud",
    authorize: true,
    fields: [TOKEN, { key: "hostname", label: "Servidor (cuentas europeas: eapi.pcloud.com)", optional: true }],
  },
  { type: "yandex", name: "Yandex Disk", authorize: true, fields: [TOKEN] },
  { type: "mega", name: "MEGA", fields: [{ ...USER, label: "Correo" }, PASS], help: "No funciona con verificacion en dos pasos." },
  {
    type: "koofr",
    name: "Koofr",
    fixed: { provider: "koofr" },
    fields: [{ ...USER, label: "Correo" }, { key: "password", label: "Contrasena de aplicacion", secret: true }],
  },
  {
    type: "s3",
    name: "S3 (Amazon, R2, Wasabi, Spaces, MinIO)",
    folderLabel: "Bucket y carpeta (mi-bucket/odoo)",
    fields: [
      { key: "access_key_id", label: "Access key" },
      { key: "secret_access_key", label: "Secret key", secret: true },
      { key: "region", label: "Region", optional: true },
      { key: "endpoint", label: "Endpoint (vacio si es Amazon)", optional: true },
    ],
  },
  {
    type: "b2",
    name: "Backblaze B2",
    folderLabel: "Bucket y carpeta (mi-bucket/odoo)",
    fields: [{ key: "account", label: "Key ID" }, { key: "key", label: "Application key", secret: true }],
  },
  {
    type: "google cloud storage",
    name: "Google Cloud Storage",
    folderLabel: "Bucket y carpeta (mi-bucket/odoo)",
    fixed: { bucket_policy_only: "true" },
    help: "Usa un bucket ya creado y la clave JSON de una cuenta de servicio con permiso sobre sus objetos.",
    fields: [{ key: "service_account_credentials", label: "Clave JSON", rows: 6 }],
  },
  {
    type: "azureblob",
    name: "Azure Blob",
    folderLabel: "Contenedor y carpeta (respaldos/odoo)",
    fields: [{ key: "account", label: "Cuenta de almacenamiento" }, { key: "key", label: "Clave de acceso", secret: true }],
  },
  {
    type: "sftp",
    name: "SFTP (otro servidor o VPS)",
    help: "Pon la contrasena o la clave privada.",
    fields: [
      HOST,
      { key: "port", label: "Puerto (22)", optional: true },
      USER,
      { ...PASS, optional: true },
      { key: "key_pem", label: "Clave privada", rows: 5, optional: true },
    ],
  },
  {
    type: "ftp",
    name: "FTP / FTPS",
    help: "Por defecto va sin cifrar. Para FTPS escribe true en TLS explicito.",
    fields: [HOST, { key: "port", label: "Puerto (21)", optional: true }, USER, PASS, { key: "explicit_tls", label: "TLS explicito", optional: true }],
  },
  {
    type: "webdav",
    name: "WebDAV (Nextcloud, ownCloud)",
    help: "En Nextcloud: https://tu-nube/remote.php/dav/files/USUARIO y vendor nextcloud.",
    fields: [{ key: "url", label: "URL" }, { key: "vendor", label: "Vendor (nextcloud, owncloud u other)", optional: true }, USER, PASS],
  },
];

/** The lines rclone would have in its configuration file. */
export function buildConfig(service: Service, values: Record<string, string>): string {
  if (service.paste) return values.section ?? "";
  const lines = [`type = ${service.type}`];
  for (const [key, value] of Object.entries(service.fixed ?? {})) lines.push(`${key} = ${value}`);
  // S3-compatible services differ from Amazon only by their address.
  if (service.type === "s3") lines.push(`provider = ${values.endpoint?.trim() ? "Other" : "AWS"}`);
  for (const { key } of service.fields) {
    let value = values[key]?.trim();
    if (!value) continue;
    // The token is printed between arrows and may wrap; only the JSON matters.
    if (key === "token") value = value.match(/\{[\s\S]*\}/)?.[0].replace(/[\r\n]+/g, "") ?? value;
    if (key === "service_account_credentials") value = value.replace(/[\r\n]+/g, "");
    // rclone reads the line breaks of a private key written as \n.
    if (key === "key_pem") value = value.replace(/\r/g, "").replace(/\n/g, "\\n") + "\\n";
    lines.push(`${key} = ${value}`);
  }
  return lines.join("\n");
}
