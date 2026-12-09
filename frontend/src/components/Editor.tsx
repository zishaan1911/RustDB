import type { KeyboardEvent } from 'react';

interface Props {
  sql: string;
  running: boolean;
  onChange: (sql: string) => void;
  onRun: () => void;
}

export default function Editor({ sql, running, onChange, onRun }: Props) {
  function onKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      onRun();
    } else if (e.key === 'Tab' && !e.shiftKey) {
      // Insert two spaces instead of moving focus; Shift+Tab remains the keyboard way out.
      e.preventDefault();
      const el = e.currentTarget;
      const { selectionStart: s, selectionEnd: end } = el;
      onChange(el.value.slice(0, s) + '  ' + el.value.slice(end));
      requestAnimationFrame(() => el.setSelectionRange(s + 2, s + 2));
    }
  }

  return (
    <section aria-label="SQL editor" className="flex flex-col gap-2">
      <label htmlFor="sql" className="text-sm font-semibold">
        SQL
      </label>
      <textarea
        id="sql"
        value={sql}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
        spellCheck={false}
        rows={8}
        className="w-full resize-y rounded border border-slate-300 bg-transparent p-2 font-mono text-sm dark:border-slate-600"
      />
      <div className="flex items-center gap-3">
        <button
          type="button"
          onClick={onRun}
          disabled={running || sql.trim() === ''}
          className="rounded bg-indigo-600 px-4 py-1.5 text-sm font-medium text-white hover:bg-indigo-700 disabled:opacity-50"
        >
          {running ? 'Running…' : 'Run'}
        </button>
        <span className="text-xs text-slate-500">Ctrl/Cmd+Enter to run</span>
      </div>
    </section>
  );
}
