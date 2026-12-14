import { useState } from "react";

interface Props {
  /** File name without extension. */
  name: string;
  load: () => Promise<string>;
  onError: (err: unknown) => void;
}

/** The part of a report before the full log; a raw log is reduced to its error lines. */
function errorsOf(text: string) {
  const cut = text.indexOf("================ LOG COMPLETO");
  if (cut > 0) return text.slice(0, cut).trim();
  const bad = text.split("\n").filter((l) => / (ERROR|CRITICAL) |^Traceback|Error: /.test(l));
  return bad.join("\n") || "No hay errores en el log.";
}

/** "Ver mas": the whole log as plain text in a new tab, as a file, or just its errors copied. */
export default function LogActions({ name, load, onError }: Props) {
  const [copied, setCopied] = useState(false);
  const blob = (text: string) => URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" }));

  const open = async () => {
    // Opened before the request so the browser does not block it as a popup.
    const tab = window.open("", "_blank");
    try {
      const url = blob(await load());
      if (tab) tab.location.href = url;
      else window.location.href = url;
    } catch (err) {
      tab?.close();
      onError(err);
    }
  };

  const download = async () => {
    try {
      const a = document.createElement("a");
      a.href = blob(await load());
      a.download = `${name}.txt`;
      a.click();
      URL.revokeObjectURL(a.href);
    } catch (err) {
      onError(err);
    }
  };

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(errorsOf(await load()));
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    } catch (err) {
      onError(err);
    }
  };

  return (
    <div className="row log-actions">
      <button type="button" className="link" onClick={open}>
        Ver mas (.txt)
      </button>
      <button type="button" className="link" onClick={download}>
        Descargar
      </button>
      <button type="button" className="link" onClick={copy}>
        {copied ? "Copiado" : "Copiar errores"}
      </button>
    </div>
  );
}
