import { FormEvent, useEffect, useState } from "react";
import { api, Environment, MergeReport } from "./api";

const MARK: Record<MergeReport["results"][number]["result"], string> = {
  merged: "Fusionado",
  nothing: "Sin cambios",
  conflict: "Conflicto",
  error: "No se pudo",
  skipped: "Omitido",
};

/** Merges another branch into the one this environment follows; GitHub does the merge. */
export default function MergeCard({ env, projectId, onError }: { env: Environment; projectId: string; onError: (e: unknown) => void }) {
  const [branches, setBranches] = useState<string[]>([]);
  const [from, setFrom] = useState("");
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<MergeReport | undefined>(undefined);

  useEffect(() => {
    api
      .branches(projectId)
      .then((b) => setBranches(b.map((x) => x.name).filter((n) => n !== env.branch)))
      .catch(onError);
  }, [projectId, env.branch, onError]);

  const production = env.stage === "production";
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const sure = production
      ? `Fusionar ${from} en ${env.branch}? Producción se actualizará con ese código.`
      : `Fusionar ${from} en ${env.branch}?`;
    if (!from || !confirm(sure)) return;
    setBusy(true);
    setReport(undefined);
    try {
      setReport(await api.merge(env.id, from));
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card">
      <h3>Fusionar una rama en {env.branch}</h3>
      <p className="muted">
        GitHub hace la fusión y el entorno se actualiza solo en cerca de un minuto. Si hay conflictos, se resuelven con
        git en tu equipo.
      </p>
      {production && (
        <p className="muted">
          Para que nadie salte este paso, protege también la rama {env.branch} en GitHub (Settings, Branches) y deja
          que solo la actualice quien deba.
        </p>
      )}
      <form className="row" onSubmit={submit}>
        <select value={from} onChange={(e) => setFrom(e.target.value)}>
          <option value="">Elige la rama...</option>
          {branches.map((b) => (
            <option key={b}>{b}</option>
          ))}
        </select>
        <button disabled={busy || !from}>{busy ? "Fusionando..." : "Fusionar"}</button>
      </form>
      {report?.results.map((r) => (
        <p key={r.repo} className={r.result === "merged" || r.result === "nothing" ? "muted" : "error"}>
          <b>{r.repo}</b>: {MARK[r.result]}. {r.message}
        </p>
      ))}
    </div>
  );
}
