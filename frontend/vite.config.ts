import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const target = 'http://127.0.0.1:5433';
const routes = ['/query', '/tables', '/models', '/health', '/metrics', '/transactions', '/admin'];

export default defineConfig({
  base: '/',
  plugins: [react()],
  server: {
    proxy: Object.fromEntries(routes.map((r) => [r, target])),
  },
});
