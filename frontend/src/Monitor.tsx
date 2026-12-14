import { useEffect, useState } from "react";
import { api, Environment, Stats } from "./api";

const bytes = (n: number | null) =>
  n === null ? "-" : n >= 1024 ** 3 ? `${(n / 1024 ** 3).toFixed(2)} GB` : `${(n / 1024 ** 2).toFixed(1)} MB`;

// Samples only live while the tab is open.
const KEEP = 60;

function Line({ values, max }: { values: number[]; max: number }) {
  const points = values.map((v, i) => `${(i / (KEEP - 1)) * 300},${58 - (Math.min(v, max) / (max || 1)) * 56}`);
  return (
    <svg className="spark" viewBox="0 0 300 60" preserveAspectRatio="none">
      <polyline points={points.join(" ")} />
    </svg>
  );
}

function Metric({ title, value, hint, values, max }: { title: string; value: string; hint?: string; values?: number[]; max?: number }) {
  return (
    <div className="card metric">
      <span className="muted">{title}</span>
      <b>{value}</b>
      {hint && <span className="muted">{hint}</span>}
      {values && <Line values={values} max={max ?? Math.max(1, ...values)} />}
    </div>
  );
}

export default function Monitor({ env }: { env: Environment }) {
  const [samples, setSamples] = useState<Stats[]>([]);
  const [error, setError] = useState("");

  useEffect(() => {
    let alive = true;
    let timer: number | undefined;
    // One request at a time: reading usage takes a couple of seconds.
    const run = async () => {
      try {
        const s = await api.stats(env.id);
        if (!alive) return;
        setSamples((old) => [...old, s].slice(-KEEP));
        setError("");
      } catch (err) {
        if (alive) setError((err as Error).message);
      }
      if (alive) timer = window.setTimeout(run, 3000);
    };
    run();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [env.id]);

  const last = samples[samples.length - 1];
  if (!last) return <p className="muted">{error || "Midiendo..."}</p>;

  const series = (pick: (s: Stats) => number | undefined) => samples.map((s) => pick(s) ?? 0);
  const container = (title: string, key: "odoo" | "postgres") => {
    const u = last[key];
    return (
      <>
        <Metric
          title={`CPU ${title}`}
          value={u ? `${u.cpu.toFixed(1)} %` : "detenido"}
          hint="100 % = un nucleo"
          values={series((s) => s[key]?.cpu)}
          max={Math.max(100, ...series((s) => s[key]?.cpu))}
        />
        <Metric
          title={`Memoria ${title}`}
          value={u ? `${u.memory_mb.toFixed(0)} MB` : "detenido"}
          hint={u ? `limite ${(u.memory_limit_mb / 1024).toFixed(1)} GB` : undefined}
          values={series((s) => s[key]?.memory_mb)}
        />
      </>
    );
  };

  return (
    <div>
      {error && <p className="error">{error}</p>}
      <div className="metrics">
        {container("Odoo", "odoo")}
        {container("PostgreSQL", "postgres")}
        <Metric
          title="Respuesta HTTP"
          value={last.http_ms === null ? "no responde" : `${last.http_ms} ms`}
          values={series((s) => s.http_ms ?? undefined)}
        />
        <Metric title="Bases de datos" value={bytes(last.database_bytes)} />
        <Metric title="Archivos (filestore)" value={bytes(last.filestore_bytes)} />
      </div>
      <p className="muted">Se mide cada pocos segundos mientras esta pestana esta abierta; no se guarda historico.</p>
    </div>
  );
}
