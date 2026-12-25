import type { Role } from "./access";

export type Stage = "production" | "staging" | "development";

export interface Environment {
  id: string;
  project_id: string;
  stage: Stage;
  branch: string;
  name: string;
  odoo_version: string;
  status: string;
  live_status?: string;
  quick_update: boolean;
  activity?: "queued" | "building" | "deploying" | null;
  last_build?: string | null;
  url: string;
  created_at: string;
}

export interface Project {
  id: string;
  name: string;
  odoo_version: string;
  created_at: string;
}

export interface ProjectSummary extends Project {
  environments: Environment[];
  role: Role;
}

export interface Me {
  id: string;
  email: string;
  is_admin: boolean;
  can_create: boolean;
}

export interface Member {
  user_id: string;
  email: string | null;
  role: Role;
  owner: boolean;
  since: string;
}

export interface Invite {
  id: string;
  role: Role;
  expires_at: string;
}

export interface Account {
  id: string;
  email: string;
  is_admin: boolean;
  disabled: boolean;
  projects: number;
}

/** What the "Probar" button of a repository found. `ok: null` is a warning, not a failure. */
export interface RepoTest {
  ok: boolean;
  checks: { name: string; ok: boolean | null; detail: string }[];
}

export interface Repo {
  id: string;
  repo_url: string;
  dir: string;
  branch: string;
  has_token: boolean;
  run_tests: boolean;
  addons_dir: string;
  webhook_url: string;
  webhook_secret: string;
}

export interface SmtpSettings {
  configured: boolean;
  host?: string;
  port?: number;
  username?: string;
  has_password?: boolean;
  from_email?: string;
  security?: "starttls" | "tls" | "none";
}

export interface SmtpInput {
  host: string;
  port: number;
  username: string;
  /** Empty keeps the saved one. */
  password: string;
  from_email: string;
  security: "starttls" | "tls" | "none";
}

export interface Activity {
  id: string;
  actor: string;
  env_name: string | null;
  action: "deploy" | "merge" | "branch" | "backup" | "restore" | "shell" | "env_created" | "env_deleted";
  detail: string;
  created_at: string;
}

export interface MergeReport {
  results: { repo: string; result: "merged" | "nothing" | "conflict" | "error" | "skipped"; message: string }[];
}

export interface Deployment {
  id: string;
  repo_id: string | null;
  trigger: string;
  status: string;
  commit_sha: string | null;
  commit_message: string | null;
  commit_author: string | null;
  log: string;
  created_at: string;
  finished_at: string | null;
}

export interface Build {
  id: string;
  instance_id?: string;
  repo_id: string | null;
  branch: string;
  commit_sha: string | null;
  commit_message: string | null;
  commit_author: string | null;
  trigger: string;
  status: "queued" | "running" | "success" | "failed";
  run_tests: boolean;
  summary: string;
  excerpt: string;
  log: string;
  created_at: string;
  finished_at: string | null;
}

export interface Backup {
  id: string;
  kind: "manual" | "daily" | "scheduled" | "pre_restore";
  status: "running" | "success" | "failed";
  size_kb: number;
  detail: string;
  created_at: string;
  remote: string;
  remote_status: "" | "uploading" | "done" | "failed";
  remote_detail: string;
}

export interface Storage {
  kind: string;
  folder: string;
}

/** How a developer reaches the container of an environment over SSH (never the server itself). */
export interface SshAccess {
  /** False when this panel does not offer the SSH door. */
  enabled: boolean;
  configured: boolean;
  fingerprint: string;
  /** Addresses and ranges allowed to connect, one per line. */
  allowed_ips: string;
  host: string;
  port: number;
  /** The SSH user name is the environment's name. */
  user: string;
}

export interface IdleSetting {
  /** Hours without use before it is switched off; 0 is never. */
  hours: number;
  choices: number[];
  /** Only development and staging, and only when the server can see who uses them. */
  applies: boolean;
}

export interface BackupSchedule {
  /** Hours between automatic backups; 0 is off. */
  hours: number;
  choices: number[];
  /** Only production has automatic backups. */
  applies: boolean;
}

export interface Usage {
  cpu: number;
  memory_mb: number;
  memory_limit_mb: number;
}

export interface Stats {
  odoo: Usage | null;
  postgres: Usage | null;
  database_bytes: number | null;
  filestore_bytes: number | null;
  http_ms: number | null;
}

export interface GitRepo {
  repo_id: string;
  dir: string;
  branch: string;
  has_token: boolean;
  changes: { status: string; path: string }[];
}

const TOKEN_KEY = "token";

export const getToken = () => localStorage.getItem(TOKEN_KEY);
export const setToken = (t: string) => localStorage.setItem(TOKEN_KEY, t);
export const clearToken = () => localStorage.removeItem(TOKEN_KEY);

export class UnauthorizedError extends Error {}

async function request(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  const token = getToken();
  if (token) headers.set("Authorization", `Bearer ${token}`);
  if (init.body) headers.set("Content-Type", "application/json");
  const res = await fetch(`/api${path}`, { ...init, headers });
  if (res.status === 401 && token) {
    clearToken();
    throw new UnauthorizedError("sesion expirada");
  }
  if (!res.ok) {
    let msg = res.statusText;
    try {
      msg = (await res.json()).error ?? msg;
    } catch {
      /* respuesta sin JSON */
    }
    throw new Error(msg);
  }
  return res;
}

const json = async <T,>(p: string, init?: RequestInit): Promise<T> =>
  (await request(p, init)).json() as Promise<T>;

const post = <T,>(p: string, body?: unknown) =>
  json<T>(p, { method: "POST", body: body === undefined ? undefined : JSON.stringify(body) });

export const api = {
  login: (email: string, password: string) => post<{ token: string }>("/auth/login", { email, password }),
  register: (email: string, password: string) => post<{ token: string }>("/auth/register", { email, password }),

  me: async () => (await json<{ user: Me }>("/auth/me")).user,
  members: (projectId: string) =>
    json<{ members: Member[]; invites: Invite[]; mail: boolean }>(`/projects/${projectId}/members`),
  addMember: (projectId: string, email: string, role: Role) =>
    post(`/projects/${projectId}/members`, { email, role }),
  changeRole: (projectId: string, userId: string, role: Role) =>
    json(`/projects/${projectId}/members/${userId}`, { method: "PUT", body: JSON.stringify({ role }) }),
  removeMember: (projectId: string, userId: string) =>
    json(`/projects/${projectId}/members/${userId}`, { method: "DELETE" }),
  createInvite: (projectId: string, role: Role) =>
    post<{ token: string; expires_at: string }>(`/projects/${projectId}/invites`, { role }),
  revokeInvite: (projectId: string, inviteId: string) =>
    json(`/projects/${projectId}/invites/${inviteId}`, { method: "DELETE" }),
  invite: (token: string) => json<{ project: string; role: Role }>(`/invites/${token}`),
  joinWithAccount: (token: string, email: string, password: string) =>
    post<{ token: string }>(`/invites/${token}/join`, { email, password }),
  acceptInvite: (token: string) => post<{ project: string }>(`/invites/${token}/accept`),
  accounts: () => json<Account[]>("/users"),
  setDisabled: (id: string, disabled: boolean) =>
    json(`/users/${id}/disabled`, { method: "PUT", body: JSON.stringify({ disabled }) }),

  // The password change ends the account's other sessions; the answer has a fresh token for this one.
  changePassword: async (current: string, next: string) => {
    const r = await json<{ changed: boolean; token?: string }>("/auth/password", {
      method: "PUT",
      body: JSON.stringify({ current, new: next }),
    });
    if (r.token) setToken(r.token);
    return r;
  },

  projects: () => json<ProjectSummary[]>("/projects"),
  createProject: (name: string, odoo_version: string, branch: string, email: string, password: string) =>
    post<{ project: Project; environment: Environment; admin_password: string }>("/projects", {
      name,
      odoo_version,
      branch,
      admin_email: email,
      admin_login_password: password,
    }),
  project: (id: string) => json<{ project: Project; role: Role; environments: Environment[] }>(`/projects/${id}`),
  deleteProject: (id: string) => json(`/projects/${id}`, { method: "DELETE" }),
  projectBuilds: (id: string) => json<Build[]>(`/projects/${id}/builds`),
  branches: (projectId: string) => json<{ name: string; repos: string[] }[]>(`/projects/${projectId}/branches`),
  createEnvironment: (projectId: string, branch: string, stage: Exclude<Stage, "production">) =>
    post<Environment>(`/projects/${projectId}/environments`, { branch, stage }),
  createBranch: (projectId: string, name: string, from?: string) =>
    post<{ name: string; created: string[]; failed: string[] }>(`/projects/${projectId}/branches`, { name, from }),
  merge: (envId: string, from: string) => post<MergeReport>(`/instances/${envId}/merge`, { from }),
  activity: (projectId: string) => json<Activity[]>(`/projects/${projectId}/activity`),
  history: (envId: string, p: { tab: string; q?: string; before?: string; limit?: number }) => {
    const qs = new URLSearchParams({ tab: p.tab });
    if (p.q) qs.set("q", p.q);
    if (p.before) qs.set("before", p.before);
    if (p.limit) qs.set("limit", String(p.limit));
    return json<{ builds: Build[]; deployments: Deployment[]; more: boolean }>(`/instances/${envId}/history?${qs}`);
  },

  smtp: () => json<SmtpSettings>("/smtp"),
  saveSmtp: (b: SmtpInput) => json<{ saved: boolean }>("/smtp", { method: "PUT", body: JSON.stringify(b) }),
  testSmtp: (to: string) => post<{ sent: boolean }>("/smtp/test", { to }),
  inviteByEmail: (projectId: string, emails: string[], role: Role) =>
    post<{ results: { email: string; status: "sent" | "error"; message?: string }[] }>(
      `/projects/${projectId}/invites/email`,
      { emails, role },
    ),
  forgot: (email: string) => post<{ sent: boolean }>("/auth/forgot", { email }),
  reset: (token: string, password: string) => post<{ changed: boolean }>("/auth/reset", { token, password }),

  repos: (projectId: string) => json<Repo[]>(`/projects/${projectId}/repos`),
  addRepo: (
    projectId: string,
    body: { repo_url: string; branch: string; token?: string; run_tests: boolean; addons_dir: string },
  ) => post<Repo>(`/projects/${projectId}/repos`, body),
  updateRepo: (
    projectId: string,
    repoId: string,
    body: { branch: string; token?: string; run_tests: boolean; addons_dir: string },
  ) => json<Repo>(`/projects/${projectId}/repos/${repoId}`, { method: "PUT", body: JSON.stringify(body) }),
  removeRepo: (projectId: string, repoId: string) =>
    json(`/projects/${projectId}/repos/${repoId}`, { method: "DELETE" }),
  testRepo: (projectId: string, repoId: string) =>
    json<RepoTest>(`/projects/${projectId}/repos/${repoId}/test`, { method: "POST" }),

  createDatabase: (id: string, email: string, password: string) =>
    post(`/instances/${id}/database`, { email, password }),
  installModules: (id: string) => post(`/instances/${id}/modules`),
  setMode: (id: string, quick_update: boolean) =>
    json(`/instances/${id}/mode`, { method: "PUT", body: JSON.stringify({ quick_update }) }),
  backups: (id: string) => json<Backup[]>(`/instances/${id}/backups`),
  createBackup: (id: string) => post(`/instances/${id}/backups`),
  deleteBackup: (id: string, backupId: string) => json(`/instances/${id}/backups/${backupId}`, { method: "DELETE" }),
  restoreBackup: (id: string, backupId: string, target_id: string) =>
    post(`/instances/${id}/backups/${backupId}/restore`, { target_id }),
  uploadBackup: (id: string, backupId: string) => post(`/instances/${id}/backups/${backupId}/upload`),
  downloadBackup: async (id: string, backupId: string, maximum = false) => {
    const path = `/instances/${id}/backups/${backupId}/download`;
    const { ticket } = await post<{ ticket: string }>(path);
    // The browser saves it itself (the server sends it as an attachment), however big it is.
    window.location.assign(`/api${path}?ticket=${ticket}${maximum ? "&compresion=maxima" : ""}`);
  },
  ssh: (id: string) => json<SshAccess>(`/instances/${id}/ssh`),
  makeSshKey: (id: string) => post<SshAccess & { private_key: string }>(`/instances/${id}/ssh/key`),
  setSshIps: (id: string, ips: string) =>
    json<SshAccess>(`/instances/${id}/ssh/ips`, { method: "PUT", body: JSON.stringify({ ips }) }),
  disableSsh: (id: string) => json<SshAccess>(`/instances/${id}/ssh`, { method: "DELETE" }),
  idleStop: (id: string) => json<IdleSetting>(`/instances/${id}/idle-stop`),
  setIdleStop: (id: string, hours: number) =>
    json<{ hours: number }>(`/instances/${id}/idle-stop`, { method: "PUT", body: JSON.stringify({ hours }) }),
  backupSchedule: (id: string) => json<BackupSchedule>(`/instances/${id}/backup-schedule`),
  setBackupSchedule: (id: string, hours: number) =>
    json<{ hours: number }>(`/instances/${id}/backup-schedule`, { method: "PUT", body: JSON.stringify({ hours }) }),
  storage: (projectId: string) => json<Storage | null>(`/projects/${projectId}/storage`),
  saveStorage: (projectId: string, config: string, folder: string) =>
    json<Storage>(`/projects/${projectId}/storage`, { method: "PUT", body: JSON.stringify({ config, folder }) }),
  deleteStorage: (projectId: string) => json(`/projects/${projectId}/storage`, { method: "DELETE" }),
  stats: (id: string) => json<Stats>(`/instances/${id}/stats`),
  shellTicket: (id: string) => post<{ ticket: string }>(`/instances/${id}/shell`),
  files: (id: string) => json<string[]>(`/instances/${id}/files`),
  readFile: (id: string, path: string) => json<{ content: string }>(`/instances/${id}/file?path=${encodeURIComponent(path)}`),
  writeFile: (id: string, path: string, content: string) =>
    json(`/instances/${id}/file`, { method: "PUT", body: JSON.stringify({ path, content }) }),
  applyEdits: (id: string) => post(`/instances/${id}/apply`),
  upgradeTest: (id: string) => post(`/instances/${id}/upgrade-test`),
  gitChanges: (id: string) => json<GitRepo[]>(`/instances/${id}/git`),
  gitCommit: (id: string, repo_id: string, message: string, files: string[]) =>
    post<{ sha: string; branch: string }>(`/instances/${id}/git/commit`, { repo_id, message, files }),
  connect: (id: string) => post<{ url: string }>(`/instances/${id}/connect`),
  start: (id: string) => post(`/instances/${id}/start`),
  stop: (id: string) => post(`/instances/${id}/stop`),
  refresh: (id: string) => post(`/instances/${id}/refresh`),
  removeEnvironment: (id: string) => json(`/instances/${id}`, { method: "DELETE" }),
  builds: (id: string) => json<Build[]>(`/instances/${id}/builds`),
  startBuild: (id: string, repoId?: string, branch?: string) =>
    post<Build>(`/instances/${id}/builds`, { repo_id: repoId, branch }),
  deploy: (id: string, repoId?: string) => post<Deployment>(`/instances/${id}/deploy`, { repo_id: repoId }),
  deployments: (id: string) => json<Deployment[]>(`/instances/${id}/deployments`),
  logs: async (id: string, tail = 300) => (await request(`/instances/${id}/logs?tail=${tail}`)).text(),
  report: async (envId: string, jobId: string) => (await request(`/instances/${envId}/report/${jobId}`)).text(),
};
