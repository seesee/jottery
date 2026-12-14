import { describe, it, expect, vi, beforeAll, afterEach } from 'vitest';
import { render, screen, fireEvent, cleanup } from '@testing-library/svelte';
import { addMessages, init } from 'svelte-i18n';
import en from './locales/en-GB.json';
import AdminApp from './AdminApp.svelte';
import UserApp from './UserApp.svelte';

const signedIn = vi.hoisted(() => ({
  restoring: false,
  isAuthenticated: true,
  mustChangePassword: false,
  sessionExpired: false,
  user: { email: 'someone@example.com' },
  restore: () => {},
  logout: async () => {},
}));

vi.mock('./lib/auth.svelte', () => ({ auth: signedIn }));
vi.mock('./lib/userAuth.svelte', () => ({ userAuth: signedIn }));

// The pages load from the server as they mount, and aren't what is tested here
vi.mock('./pages/Dashboard.svelte', () => ({ default: () => {} }));
vi.mock('./pages/Users.svelte', () => ({ default: () => {} }));
vi.mock('./pages/Audit.svelte', () => ({ default: () => {} }));
vi.mock('./pages/Settings.svelte', () => ({ default: () => {} }));
vi.mock('./pages/Login.svelte', () => ({ default: () => {} }));
vi.mock('./pages/user/Account.svelte', () => ({ default: () => {} }));
vi.mock('./pages/user/UserSettings.svelte', () => ({ default: () => {} }));
vi.mock('./pages/user/Login.svelte', () => ({ default: () => {} }));

const current = (name: string) => screen.getByRole('button', { name }).getAttribute('aria-current');

describe('Navigation', () => {
  beforeAll(async () => {
    addMessages('en-GB', en);
    await init({ fallbackLocale: 'en-GB', initialLocale: 'en-GB' });
  });

  afterEach(cleanup);

  // The current page was shown by colour alone
  it('tells assistive technology which admin page is open', async () => {
    render(AdminApp);
    expect(current(en.nav.dashboard)).toBe('page');
    expect(current(en.nav.users)).toBeNull();

    await fireEvent.click(screen.getByRole('button', { name: en.nav.users }));

    expect(current(en.nav.users)).toBe('page');
    expect(current(en.nav.dashboard)).toBeNull();
  });

  it('tells assistive technology which portal tab is open', async () => {
    render(UserApp);
    expect(current(en.userPortal.tabs.account)).toBe('page');
    expect(current(en.userPortal.tabs.settings)).toBeNull();

    await fireEvent.click(screen.getByRole('button', { name: en.userPortal.tabs.settings }));

    expect(current(en.userPortal.tabs.settings)).toBe('page');
    expect(current(en.userPortal.tabs.account)).toBeNull();
  });
});
