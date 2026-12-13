import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, cleanup } from '@testing-library/svelte';
import { addMessages, init } from 'svelte-i18n';
import en from '../locales/en-GB.json';
import { ApiError } from '../lib/dashboardClient';
import Login from './Login.svelte';

const mocks = vi.hoisted(() => ({ login: vi.fn() }));

vi.mock('../lib/api', async () => {
  const { ApiError } = await vi.importActual<typeof import('../lib/dashboardClient')>('../lib/dashboardClient');
  return { ApiError };
});

vi.mock('../lib/auth.svelte', () => ({ auth: { sessionExpired: false, login: mocks.login } }));

async function signInRefusedWith(error: unknown) {
  mocks.login.mockRejectedValueOnce(error);
  const { container } = render(Login);
  await fireEvent.input(container.querySelector('#email')!, { target: { value: 'someone@example.com' } });
  await fireEvent.input(container.querySelector('#password')!, { target: { value: 'the-password' } });
  await fireEvent.submit(container.querySelector('form')!);
  return (await screen.findByRole('alert')).textContent?.trim();
}

describe('Admin sign-in refusals', () => {
  beforeAll(async () => {
    addMessages('en-GB', en);
    await init({ fallbackLocale: 'en-GB', initialLocale: 'en-GB' });
  });

  beforeEach(() => {
    mocks.login.mockReset();
  });

  afterEach(cleanup);

  it('says the address or password is wrong', async () => {
    expect(await signInRefusedWith(new ApiError(401, 'Unauthorized'))).toBe(en.login.errors.invalidCredentials);
  });

  it('says the account is not an admin', async () => {
    expect(await signInRefusedWith(new ApiError(403, 'Admin access required'))).toBe(en.login.errors.adminRequired);
  });

  it('says the account was deactivated, not that it lacks the admin role', async () => {
    expect(await signInRefusedWith(new ApiError(403, 'Account deactivated'))).toBe(
      en.userPortal.login.errors.accountInactive,
    );
  });

  it('says the account is waiting for approval', async () => {
    expect(await signInRefusedWith(new ApiError(403, 'Account pending admin approval'))).toBe(
      en.userPortal.login.errors.accountPending,
    );
  });

  // The proxy's address allow-list answers 403 with no body
  it('does not blame the account for a refusal that says nothing', async () => {
    expect(await signInRefusedWith(new ApiError(403, ''))).toBe(en.errors.forbidden);
  });
});
