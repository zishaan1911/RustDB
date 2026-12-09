import type { RunOutcome, StatementResult, Value } from '../types';

function Cell({ v }: { v: Value }) {
  if (v === null) return <td className="px-2 py-1 italic text-slate-400">NULL</td>;
  if (typeof v === 'number') return <td className="px-2 py-1 text-right tabular-nums">{String(v)}</td>;
  return <td className="px-2 py-1">{String(v)}</td>;
}

function Panel({ r, index, elapsedMs }: { r: StatementResult; index: number; elapsedMs: number }) {
  const hasRows = r.columns.length > 0;
  return (
    <section
      aria-label={`Statement ${index + 1} result`}
      className="rounded border border-slate-200 dark:border-slate-700"
    >
      <p className="border-b border-slate-200 px-2 py-1 text-xs text-slate-500 dark:border-slate-700">
        {hasRows ? `${r.rows.length} row${r.rows.length === 1 ? '' : 's'}` : `${r.rows_affected} row${r.rows_affected === 1 ? '' : 's'} affected`}
        {' · '}
        {elapsedMs.toFixed(1)} ms (whole request)
      </p>
      {hasRows && (
        <div className="max-h-96 overflow-auto">
          <table className="min-w-full border-collapse font-mono text-sm">
            <thead>
              <tr>
                {r.columns.map((c, i) => (
                  <th
                    key={i}
                    scope="col"
                    className="sticky top-0 bg-slate-100 px-2 py-1 text-left font-semibold dark:bg-slate-800"
                  >
                    {c}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {r.rows.map((row, i) => (
                <tr key={i} className="border-t border-slate-100 dark:border-slate-800">
                  {row.map((v, j) => (
                    <Cell key={j} v={v} />
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

export default function Results({ outcome }: { outcome: RunOutcome | null }) {
  if (!outcome) return null;
  if (!outcome.ok) {
    return (
      <div role="alert" className="rounded border border-red-300 bg-red-50 p-3 text-sm text-red-800 dark:border-red-800 dark:bg-red-950 dark:text-red-200">
        <strong className="font-mono">{outcome.error.code}</strong>: {outcome.error.message}
        <span className="ml-2 text-xs opacity-70">{outcome.elapsedMs.toFixed(1)} ms</span>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-3" aria-live="polite">
      {outcome.results.map((r, i) => (
        <Panel key={i} r={r} index={i} elapsedMs={outcome.elapsedMs} />
      ))}
    </div>
  );
}
