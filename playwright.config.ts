import { defineConfig, devices } from '@playwright/test';

// Cross-browser matrix triples wall time and flake surface, so it's off by
// default locally. CI defines all the projects, but test.yml selects Chromium
// with --project=chromium, so Firefox and WebKit don't run there either. Set
// FULL_MATRIX=1 to run all three.
const RUN_FULL_MATRIX = !!process.env.CI || !!process.env.FULL_MATRIX;

// Ports can be moved (E2E_WEB_PORT, E2E_ADMIN_PORT) so that two checkouts can run
// the suite at once without one reusing the other's dev server.
const WEB_PORT = Number(process.env.E2E_WEB_PORT) || 5173;
const ADMIN_PORT = Number(process.env.E2E_ADMIN_PORT) || 5174;
process.env.ADMIN_BASE_URL ??= `http://localhost:${ADMIN_PORT}`;

const allProjects = [
  {
    name: 'chromium',
    use: { ...devices['Desktop Chrome'] },
  },
  {
    name: 'firefox',
    use: { ...devices['Desktop Firefox'] },
  },
  {
    name: 'webkit',
    use: { ...devices['Desktop Safari'] },
  },
];

export default defineConfig({
  testDir: './e2e',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 1,
  // 4 workers × N projects = up to 12 browser instances on the full matrix
  workers: process.env.CI ? 1 : 4,
  reporter: 'html',
  use: {
    // Use /test path to skip landing page - each notebook path gets isolated storage
    baseURL: `http://localhost:${WEB_PORT}/test`,
    trace: 'on-first-retry',
  },

  projects: RUN_FULL_MATRIX ? allProjects : allProjects.slice(0, 1),

  webServer: [
    {
      command: `npm run dev -- --port ${WEB_PORT} --strictPort`,
      url: `http://localhost:${WEB_PORT}`,
      reuseExistingServer: !process.env.CI,
      timeout: 120000, // 2 minutes
    },
    {
      command: `npm run dev -- --port ${ADMIN_PORT} --strictPort`,
      cwd: './admin',
      url: `http://localhost:${ADMIN_PORT}`,
      reuseExistingServer: !process.env.CI,
      timeout: 120000, // 2 minutes
    },
  ],
});
