interface Props {
  items: string[];
  onPick: (sql: string) => void;
}

export default function History({ items, onPick }: Props) {
  return (
    <section aria-label="Query history">
      <h2 className="mb-1 text-sm font-semibold">History</h2>
      {items.length === 0 && <p className="text-xs text-slate-500">No queries yet</p>}
      <ul className="flex flex-col gap-1">
        {items.map((q, i) => (
          <li key={`${i}-${q}`}>
            <button
              type="button"
              onClick={() => onPick(q)}
              title={q}
              className="block w-full truncate rounded px-2 py-1 text-left font-mono text-xs hover:bg-slate-100 dark:hover:bg-slate-800"
            >
              {q.replace(/\s+/g, ' ')}
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
