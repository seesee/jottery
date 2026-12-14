import { defineConfig } from '@playwright/test';
import base from '../playwright.config';

// Runs specs against the production build served by `vite preview`, not the dev
// server: the single inlined page under its own Content-Security-Policy, which is
// what users load. Build first (`npm run build`). Used by the Built Page job in
// .github/workflows/test.yml:
//   npx playwright test --config .github/playwright.preview.config.ts e2e/smoke.spec.ts
const PORT = 4173;

export default defineConfig({
  ...base,
  testDir: '../e2e',
  // Where the main configuration puts them, which .gitignore already covers
  outputDir: '../test-results',
  reporter: [['html', { outputFolder: '../playwright-report', open: 'never' }]],
  use: {
    ...base.use,
    // /test skips the landing page, as in the main configuration
    baseURL: `http://localhost:${PORT}/test`,
  },
  webServer: {
    command: `npm run preview -- --port ${PORT} --strictPort`,
    cwd: '..',
    url: `http://localhost:${PORT}`,
    reuseExistingServer: false,
    timeout: 60000,
  },
});
