import { FormEvent, useEffect, useState } from "react";
import { api, Environment, Stage } from "./api";

interface Props {
  projectId: string;
  stage: Exclude<Stage, "production">;
  used: string[];
  onCreated: (env: Environment) => void;
  onDone: () => void;
  onCancel: () => void;
  onError: (err: unknown) => void;
}

/** Checklist of the repos' branches that have no environment yet. */
export default function BranchPicker({ projectId, stage, used, onCreated, onDone, onCancel, onError }: Props) {
  const [branches, setBranches] = useState<string[] | undefined>(undefined);
  const [picked, setPicked] = useState<string[]>([]);
  const [other, setOther] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let alive = true;
    api
      .branches(projectId)
      .then((b) => alive && setBranches(b.map((x) => x.name)))
      .catch((e) => {
        if (!alive) return;
        setBranches([]);
        onError(e);
      });
    return () => {
      alive = false;
    };
  }, [projectId, onError]);

  const free = branches?.filter((b) => !used.includes(b));
  const chosen = [...picked, ...(other.trim() ? [other.trim()] : [])];

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    try {
      for (const branch of chosen) {
        onCreated(await api.createEnvironment(projectId, branch, stage));
        setPicked((p) => p.filter((x) => x !== branch));
      }
      onDone();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="new-env" onSubmit={submit}>
      {free === undefined && <span>Leyendo ramas de GitHub...</span>}
      {free?.map((b) => (
        <label key={b} className="check">
          <input
            type="checkbox"
            checked={picked.includes(b)}
            onChange={(e) => setPicked((p) => (e.target.checked ? [...p, b] : p.filter((x) => x !== b)))}
          />
          {b}
        </label>
      ))}
      {free?.length === 0 && <span>No quedan ramas sin entorno.</span>}
      <input placeholder="u otra rama" value={other} onChange={(e) => setOther(e.target.value)} />
      <div className="row">
        <button disabled={busy || chosen.length === 0}>
          {busy ? "Creando..." : chosen.length > 1 ? `Crear ${chosen.length}` : "Crear"}
        </button>
        <button type="button" className="link light" onClick={onCancel}>
          Cancelar
        </button>
      </div>
    </form>
  );
}
