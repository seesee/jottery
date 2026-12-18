// Vite inlines the stylesheets these pages import; TypeScript 6 wants every
// side-effect import to resolve to something it knows about.
declare module '*.css';
