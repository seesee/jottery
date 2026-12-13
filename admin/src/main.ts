import './app.css';
import { mount } from 'svelte';
import App from './App.svelte';
import { initI18n, getInitialLocale } from './lib/services/i18nService';
import { storedLanguage } from './lib/language';

// The language chosen on an earlier visit, or else the browser's
const initialLocale = getInitialLocale(storedLanguage() || undefined);

// Initialise internationalisation and mount app after it's ready
initI18n(initialLocale).then(() => {
  mount(App, {
    target: document.getElementById('app')!,
  });
});
