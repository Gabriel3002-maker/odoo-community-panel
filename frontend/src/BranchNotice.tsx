import { useEffect, useState } from "react";
import { api, Environment } from "./api";

/** Warns when the environment's branch is in none of the project's repositories. */
export default function BranchNotice({ env }: { env: Environment }) {
  const [missing, setMissing] = useState(false);

  useEffect(() => {
    let alive = true;
    setMissing(false);
    api
      .branches(env.project_id)
      .then((list) => alive && setMissing(!list.some((b) => b.name === env.branch)))
      // No repositories yet, or GitHub did not answer: nothing can be said.
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [env.project_id, env.branch]);

  if (!missing) return null;
  return (
    <p className="error">
      La rama <b>{env.branch}</b> no existe en tus repositorios.{" "}
      {env.stage === "production"
        ? "El código que vino de esa rama se conserva; si nunca existió, se usa la rama de cada repositorio."
        : "Este entorno conserva el código que tiene y no recibe cambios hasta que la crees en GitHub."}
    </p>
  );
}
