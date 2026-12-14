import { KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
import { api, Environment } from "./api";
import CommitPanel from "./CommitPanel";
import { monaco } from "./monaco";

interface Props {
  env: Environment;
  onApplied: () => void;
  onError: (err: unknown) => void;
}

/** What survives leaving the tab: open files, unsaved text (in Monaco's models) and cursor positions. */
interface Session {
  tabs: string[];
  active: string;
  saved: Map<string, string>;
  views: Map<string, monaco.editor.ICodeEditorViewState | null>;
  expanded?: Set<string>;
  /** Last file list, shown while it is read again. */
  files?: string[];
}

const sessions = new Map<string, Session>();

function sessionOf(envId: string): Session {
  let s = sessions.get(envId);
  if (!s) {
    s = { tabs: [], active: "", saved: new Map(), views: new Map() };
    sessions.set(envId, s);
  }
  return s;
}

const uriOf = (envId: string, path: string) => monaco.Uri.from({ scheme: "file", path: `/${envId}/${path}` });
// Keeps a byte order mark if the file has one.
const textOf = (model: monaco.editor.ITextModel) => model.getValue(monaco.editor.EndOfLinePreference.TextDefined, true);
const baseName = (path: string) => path.slice(path.lastIndexOf("/") + 1);
const dirName = (path: string) => path.slice(0, Math.max(0, path.lastIndexOf("/")));

const ICONS: Record<string, [string, string]> = {
  py: ["py", "#4b8bbe"],
  xml: ["<>", "#e37933"],
  js: ["JS", "#cbcb41"],
  css: ["#", "#a074c4"],
  scss: ["#", "#f55385"],
  csv: ["csv", "#8dc149"],
  json: ["{}", "#cbcb41"],
  md: ["md", "#519aba"],
  po: ["po", "#8dc149"],
  pot: ["po", "#8dc149"],
};

function Icon({ path }: { path: string }) {
  const [label, color] = ICONS[path.slice(path.lastIndexOf(".") + 1)] ?? ["=", "#8a8a8a"];
  return (
    <span className="ide-icon" style={{ color }}>
      {label}
    </span>
  );
}

interface Folder {
  path: string;
  folders: Map<string, Folder>;
  files: string[];
}

function treeOf(paths: string[]): Folder {
  const root: Folder = { path: "", folders: new Map(), files: [] };
  for (const path of paths) {
    let folder = root;
    for (const part of path.split("/").slice(0, -1)) {
      let next = folder.folders.get(part);
      if (!next) {
        next = { path: folder.path ? `${folder.path}/${part}` : part, folders: new Map(), files: [] };
        folder.folders.set(part, next);
      }
      folder = next;
    }
    folder.files.push(path);
  }
  return root;
}

export default function Editor({ env, onApplied, onError }: Props) {
  const session = sessionOf(env.id);
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<monaco.editor.IStandaloneCodeEditor>();
  const wanted = useRef("");
  const [files, setFiles] = useState<string[] | undefined>(session.files);
  const [filter, setFilter] = useState("");
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState("");
  const [full, setFull] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [cursor, setCursor] = useState({ line: 1, column: 1 });
  // Monaco and the session live outside React; this forces a redraw when they change.
  const [, setRevision] = useState(0);
  const redraw = () => setRevision((n) => n + 1);

  const modelOf = (path: string) => monaco.editor.getModel(uriOf(env.id, path));
  const isDirty = (path: string) => {
    const model = modelOf(path);
    return !!model && textOf(model) !== session.saved.get(path);
  };

  const show = (path: string) => {
    const view = editor.current;
    if (!view) return;
    if (session.active && view.getModel()) session.views.set(session.active, view.saveViewState());
    session.active = path;
    view.setModel(path ? modelOf(path) : null);
    const state = session.views.get(path);
    if (state) view.restoreViewState(state);
    if (path) view.focus();
    redraw();
  };

  const open = async (path: string) => {
    wanted.current = path;
    const before = modelOf(path);
    // Already loaded: show it at once, then look for changes on the server.
    if (before) {
      if (!session.tabs.includes(path)) session.tabs.push(path);
      if (session.active !== path || editor.current?.getModel() !== before) show(path);
      if (isDirty(path)) return;
    }
    const version = before?.getVersionId();
    try {
      const { content } = await api.readFile(env.id, path);
      const model = modelOf(path);
      if (!before && !model) {
        const created = monaco.editor.createModel(content, undefined, uriOf(env.id, path));
        session.saved.set(path, textOf(created));
        session.tabs.push(path);
        setNote("");
        if (wanted.current === path) show(path);
      } else if (before && model && model.getVersionId() === version && textOf(model) !== content) {
        // A deploy changed it. Never replaces what was typed while the answer was on its way.
        model.setValue(content);
        session.saved.set(path, textOf(model));
        redraw();
      }
    } catch (err) {
      onError(err);
    }
  };

  const close = (path: string) => {
    if (isDirty(path) && !confirm(`${baseName(path)} tiene cambios sin guardar. Cerrar y descartarlos?`)) return;
    const at = session.tabs.indexOf(path);
    session.tabs.splice(at, 1);
    if (session.active === path) show(session.tabs[Math.min(at, session.tabs.length - 1)] ?? "");
    modelOf(path)?.dispose();
    session.saved.delete(path);
    session.views.delete(path);
    redraw();
  };

  useEffect(() => {
    const view = monaco.editor.create(host.current!, {
      model: null,
      theme: "vs-dark",
      automaticLayout: true,
      fontSize: 13,
      minimap: { enabled: true },
      scrollBeyondLastLine: false,
      renderWhitespace: "selection",
    });
    editor.current = view;
    view.onDidChangeModelContent(redraw);
    view.onDidChangeCursorPosition((e) => setCursor({ line: e.position.lineNumber, column: e.position.column }));
    if (session.active) open(session.active);
    return () => {
      if (session.active && view.getModel()) session.views.set(session.active, view.saveViewState());
      editor.current = undefined;
      view.dispose();
    };
  }, []);

  const loadFiles = () =>
    api
      .files(env.id)
      .then((list) => {
        session.files = list;
        setFiles(list);
        if (!session.expanded) {
          // With a single repository, start with it already open.
          const top = [...treeOf(list).folders.values()];
          session.expanded = new Set(top.length === 1 ? [top[0].path] : []);
        }
      })
      .catch(onError);
  useEffect(() => {
    loadFiles();
  }, []);

  const dirty = session.tabs.filter(isDirty);
  const active = session.active;

  useEffect(() => {
    if (dirty.length === 0) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [dirty.length]);

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
    } catch (err) {
      onError(err);
    } finally {
      setBusy(false);
    }
  };

  const save = () => {
    const path = session.active;
    const model = path ? modelOf(path) : null;
    if (!model || busy || !isDirty(path)) return;
    if (env.stage === "production" && !confirm("Vas a modificar un archivo en PRODUCCION. Continuar?")) return;
    run(async () => {
      const text = textOf(model);
      await api.writeFile(env.id, path, text);
      session.saved.set(path, text);
      setNote("Guardado. Usa 'Aplicar cambios' para que Odoo lo cargue.");
    });
  };

  const apply = () => {
    if (dirty.length && !confirm(`Hay ${dirty.length} archivo(s) sin guardar que no se aplicaran. Continuar?`)) return;
    run(async () => {
      await api.applyEdits(env.id);
      onApplied();
    });
  };

  const onKey = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
      e.preventDefault();
      save();
    }
  };

  const tree = useMemo(() => treeOf(files ?? []), [files]);
  const toggle = (path: string) => {
    const set = session.expanded!;
    if (!set.delete(path)) set.add(path);
    redraw();
  };

  const fileRow = (path: string, depth: number, withDir = false) => (
    <button
      key={path}
      className={`ide-row ${path === active ? "active" : ""}`}
      style={{ paddingLeft: 8 + depth * 12 }}
      title={path}
      onClick={() => open(path)}
    >
      <Icon path={path} />
      <span>{baseName(path)}</span>
      {withDir && <small>{dirName(path)}</small>}
      {isDirty(path) && <i className="ide-dot" />}
    </button>
  );

  const folderRows = (folder: Folder, depth: number): JSX.Element[] => [
    ...[...folder.folders.entries()]
      .sort(([a], [b]) => a.localeCompare(b))
      .flatMap(([name, child]) => {
        const isOpen = !!session.expanded?.has(child.path);
        const row = (
          <button key={child.path} className="ide-row" style={{ paddingLeft: 8 + depth * 12 }} onClick={() => toggle(child.path)}>
            <span className="ide-icon">{isOpen ? "▾" : "▸"}</span>
            <span>{name}</span>
          </button>
        );
        return isOpen ? [row, ...folderRows(child, depth + 1)] : [row];
      }),
    ...folder.files.map((path) => fileRow(path, depth)),
  ];

  const query = filter.trim().toLowerCase();
  const matches = query ? (files ?? []).filter((f) => f.toLowerCase().includes(query)) : [];
  const language = active ? modelOf(active)?.getLanguageId() : "";

  return (
    <div onKeyDownCapture={onKey}>
      <p className="notice">
        Lo que no subas con <b>Commit y push</b> se borra con el siguiente despliegue o build.
      </p>
      <div className={`ide ${full ? "full" : ""}`}>
        <aside className="ide-side">
          <div className="ide-title">
            <span>EXPLORADOR</span>
            <button title="Volver a leer la lista de archivos" onClick={loadFiles}>
              ↻
            </button>
          </div>
          <input placeholder="Buscar archivo por nombre" value={filter} onChange={(e) => setFilter(e.target.value)} />
          <div className="ide-tree">
            {!files && <p className="ide-hint">Cargando...</p>}
            {files?.length === 0 && <p className="ide-hint">No hay archivos: el entorno no tiene modulos desplegados.</p>}
            {query ? matches.slice(0, 200).map((f) => fileRow(f, 0, true)) : folderRows(tree, 0)}
            {query && matches.length === 0 && <p className="ide-hint">Sin resultados.</p>}
            {matches.length > 200 && <p className="ide-hint">Hay {matches.length - 200} mas: escribe mas letras.</p>}
          </div>
        </aside>
        <section className="ide-main">
          <div className="ide-bar">
            <div className="ide-tabs">
              {session.tabs.map((path) => (
                <div key={path} className={`ide-tab ${path === active ? "active" : ""}`} title={path}>
                  <button onClick={() => open(path)}>
                    <Icon path={path} />
                    {baseName(path)}
                  </button>
                  <button className="ide-close" aria-label={`Cerrar ${baseName(path)}`} onClick={() => close(path)}>
                    {isDirty(path) ? "●" : "×"}
                  </button>
                </div>
              ))}
            </div>
            <div className="ide-actions">
              <button disabled={!active || !isDirty(active) || busy} onClick={save} title="Ctrl+S">
                Guardar
              </button>
              <button disabled={busy || !!env.activity} onClick={apply} title="Actualiza los modulos instalados y reinicia Odoo">
                Aplicar cambios
              </button>
              <button disabled={busy || !!env.activity} onClick={() => setCommitting(true)} title="Sube tus cambios a GitHub">
                Commit y push
              </button>
              <button onClick={() => setFull(!full)}>{full ? "Reducir" : "Ampliar"}</button>
            </div>
          </div>
          <div className="ide-body">
            <div className="ide-host" ref={host} />
            {!active && (
              <div className="ide-empty">
                <b>Elige un archivo del explorador</b>
                <span>Ctrl+S guarda · Ctrl+F busca en el archivo · F1 muestra todos los comandos</span>
              </div>
            )}
            {committing && (
              <CommitPanel
                env={env}
                unsaved={dirty.length}
                onClose={() => setCommitting(false)}
                onDone={(message) => {
                  setCommitting(false);
                  setNote(message);
                }}
              />
            )}
          </div>
          <div className="ide-status">
            <span>{note || active || env.branch}</span>
            {active && (
              <span>
                {isDirty(active) ? "sin guardar · " : ""}Ln {cursor.line}, Col {cursor.column} · {language}
              </span>
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
