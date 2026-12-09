import type { ModelInfo, TableInfo } from '../types';

interface Props {
  tables: TableInfo[];
  models: ModelInfo[];
  error: string | null;
  onPickTable: (name: string) => void;
}

export default function Sidebar({ tables, models, error, onPickTable }: Props) {
  return (
    <nav
      aria-label="Schema"
      className="w-64 shrink-0 overflow-y-auto border-r border-slate-200 p-3 text-sm dark:border-slate-700"
    >
      {error && (
        <p role="alert" className="mb-2 text-red-600 dark:text-red-400">
          {error}
        </p>
      )}
      <h2 className="mb-1 font-semibold">Tables</h2>
      {tables.length === 0 && <p className="text-slate-500">No tables</p>}
      <ul>
        {tables.map((t) => (
          <li key={t.name} className="mb-1">
            <details>
              <summary className="cursor-pointer rounded px-1 py-0.5 hover:bg-slate-100 dark:hover:bg-slate-800">
                <button
                  type="button"
                  onClick={(e) => {
                    e.preventDefault();
                    onPickTable(t.name);
                  }}
                  className="rounded font-mono underline-offset-2 hover:underline"
                  title={`SELECT * FROM ${t.name}`}
                >
                  {t.name}
                </button>
              </summary>
              <ul className="ml-4 mt-1 font-mono text-xs">
                {t.columns.map((c) => (
                  <li key={c.name}>
                    {c.name} <span className="text-slate-500">{c.data_type}{c.nullable ? '' : ' not null'}</span>
                  </li>
                ))}
                {t.indexes.map((i) => (
                  <li key={i.name} className="text-slate-500">
                    index {i.name} ({i.column})
                  </li>
                ))}
              </ul>
            </details>
          </li>
        ))}
      </ul>
      <h2 className="mb-1 mt-4 font-semibold">Models</h2>
      {models.length === 0 && <p className="text-slate-500">No models</p>}
      <ul>
        {models.map((m) => (
          <li key={m.name} className="mb-2">
            <div className="font-mono">{m.name}</div>
            <div className="text-xs text-slate-500">
              {m.algorithm} on {m.table}
            </div>
            <div className="text-xs text-slate-500">
              {Object.entries(m.metrics)
                .map(([k, v]) => `${k}=${Number(v.toFixed(4))}`)
                .join(', ')}
            </div>
          </li>
        ))}
      </ul>
    </nav>
  );
}
