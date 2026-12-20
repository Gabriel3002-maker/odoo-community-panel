import type { Stage } from "./api";

export type Role = "lead" | "developer" | "consultant";

export type Action =
  | "view"
  | "logs"
  | "start"
  | "connect"
  | "develop"
  | "backup"
  | "restore"
  | "deleteEnv"
  | "createDev"
  | "manage"
  | "team";

export const ROLE_LABEL: Record<Role, string> = {
  lead: "Lider",
  developer: "Desarrollador",
  consultant: "Consultor",
};

/** The same table as the server's (`backend/src/access.rs`); the server is the one that enforces it. */
export function can(role: Role, action: Action, stage: Stage | ""): boolean {
  const sandbox = stage === "development" || stage === "staging";
  const shared = stage === "staging" || stage === "production";
  if (role === "lead") return true;
  if (action === "view") return role !== "consultant" || stage !== "development";
  if (role === "developer") {
    if (action === "logs" || action === "createDev") return true;
    if (action === "deleteEnv") return stage === "development";
    return ["start", "connect", "develop", "backup", "restore"].includes(action) && sandbox;
  }
  return (action === "start" || action === "backup") && shared;
}
