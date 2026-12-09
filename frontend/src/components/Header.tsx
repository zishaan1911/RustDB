interface Props {
  online: boolean;
  token: string;
  onToken: (t: string) => void;
}

export default function Header({ online, token, onToken }: Props) {
  return (
    <header className="flex items-center gap-4 border-b border-slate-200 px-4 py-2 dark:border-slate-700">
      <h1 className="text-lg font-semibold">RustDB</h1>
      <span role="status" className="flex items-center gap-1.5 text-sm">
        <span
          aria-hidden="true"
          className={`inline-block h-2.5 w-2.5 rounded-full ${online ? 'bg-green-500' : 'bg-red-500'}`}
        />
        {online ? 'Connected' : 'Disconnected'}
      </span>
      <div className="ml-auto flex items-center gap-2">
        <label htmlFor="token" className="text-sm">
          API token
        </label>
        <input
          id="token"
          type="password"
          autoComplete="off"
          value={token}
          onChange={(e) => onToken(e.target.value)}
          placeholder="key_id.secret"
          className="w-56 rounded border border-slate-300 bg-transparent px-2 py-1 text-sm dark:border-slate-600"
        />
      </div>
    </header>
  );
}
