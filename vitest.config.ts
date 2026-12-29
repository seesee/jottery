import { defineConfig } from 'vitest/config';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import path from 'path';

export default defineConfig({
  plugins: [svelte({ hot: !process.env.VITEST })],
  define: {
    __APP_VERSION__: JSON.stringify('test'),
  },
  test: {
    globals: true,
    environment: 'happy-dom',
    // msw 3 intercepts below happy-dom's fetch, so happy-dom's own CORS checks
    // run against the mocked sync server (another origin) and would need every
    // handler to answer preflights. The browser enforces CORS; these tests don't.
    environmentOptions: {
      happyDOM: { settings: { fetch: { disableSameOriginPolicy: true } } },
    },
    setupFiles: ['./src/test/setup.ts'],
    include: ['src/**/*.{test,spec}.{js,ts}', 'ink/**/*.{test,spec}.{js,ts}'],
    coverage: {
      provider: 'v8',
      reporter: ['text', 'json', 'html', 'lcov'],
      exclude: [
        'node_modules/',
        'src/test/',
        'ink/src/testPng.ts',
        '**/*.d.ts',
        '**/*.config.*',
        '**/mockData',
        '**/dist',
      ],
      // Every module counts, whether or not a test loads it. Components are left
      // out: they are covered by the Playwright suite, not by these tests.
      include: ['src/**/*.ts', 'ink/**/*.ts'],
      // What the suite reached in December 2026, rounded down, so that coverage
      // can't fall. Raise these as it rises.
      thresholds: {
        statements: 72,
        branches: 68,
        functions: 71,
        lines: 72,
      },
    },
  },
  resolve: {
    alias: [
      { find: '$lib', replacement: path.resolve(__dirname, './src/lib') },
      // What a browser gets, so that a test can mount a component. Not through the
      // `browser` condition, which would take msw's Node side away as well.
      // A Svelte upgrade may move these files.
      { find: /^svelte$/, replacement: path.resolve(__dirname, 'node_modules/svelte/src/index-client.js') },
      { find: /^svelte\/internal\/init-operations$/, replacement: path.resolve(__dirname, 'node_modules/svelte/src/internal/init-operations.js') },
    ],
  },
});
