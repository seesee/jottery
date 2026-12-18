import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import { viteSingleFile } from 'vite-plugin-singlefile';
import { visualizer } from 'rollup-plugin-visualizer';
import basicSsl from '@vitejs/plugin-basic-ssl';
import { viteStaticCopy } from 'vite-plugin-static-copy';
import { readFileSync, writeFileSync } from 'fs';
import { addInlineScriptHashes } from './src/lib/utils/cspHash';

// Read version from package.json
const packageJson = JSON.parse(readFileSync('./package.json', 'utf-8'));
const version = packageJson.version;

// Mobile testing configuration (via environment variables)
// Usage: VITE_HTTPS=true VITE_HOST=true VITE_ALLOWED_HOSTS=entrapta,other npm run dev
const enableHttps = process.env.VITE_HTTPS === 'true';
const enableHost = process.env.VITE_HOST === 'true';
const allowedHosts = process.env.VITE_ALLOWED_HOSTS?.split(',').filter(Boolean) || [];

// The pdf.js worker that matches the installed library (see PdfViewer.svelte)
export const PDF_WORKER = 'node_modules/pdfjs-dist/build/pdf.worker.min.mjs';

// Plugin to generate version.json during build
function generateVersionFile() {
  return {
    name: 'generate-version-file',
    writeBundle() {
      const versionData = {
        version,
        buildTime: new Date().toISOString(),
        buildHash: Date.now().toString(36), // Simple hash based on build time
      };
      writeFileSync('dist/version.json', JSON.stringify(versionData, null, 2));
      console.log('Generated version.json:', versionData);
    },
  };
}

// Plugin to allow the inlined bundle by hash, once vite-plugin-singlefile has inlined it
function hashInlineScripts() {
  return {
    name: 'csp-hash-inline-scripts',
    writeBundle() {
      const page = 'dist/index.html';
      writeFileSync(page, addInlineScriptHashes(readFileSync(page, 'utf-8')));
    },
  };
}

// https://vite.dev/config/
export default defineConfig(({ command }) => ({
  // A production build leaves out console.log, .info and .debug, which narrate
  // the unlock and sync flow to anyone who opens the console. Warnings and
  // errors stay. The calls are marked pure, so the minifier drops them (arguments
  // with side effects are still evaluated). Under Vite 8 this becomes an oxc or
  // rolldown option: see web-05.
  esbuild: command === 'build'
    ? { pure: ['console.log', 'console.info', 'console.debug'] }
    : undefined,
  // Use relative paths so the build also works when served from a subpath or file:// URL
  base: './',
  define: {
    '__APP_VERSION__': JSON.stringify(version),
  },
  plugins: [
    svelte(),
    viteSingleFile(),
    hashInlineScripts(),
    // pdf.js refuses to open a document if its worker is another version, so the
    // worker is taken from the installed package, never from a copy kept in the
    // repository. Served at /pdf.worker.min.mjs in development and written to dist.
    // stripBase puts it at the top of dist, not under dist/node_modules/….
    viteStaticCopy({
      targets: [{ src: PDF_WORKER, dest: '.', rename: { stripBase: true } }],
    }),
    generateVersionFile(),
    // Only enable HTTPS when VITE_HTTPS=true (needed for crypto.subtle on mobile)
    ...(enableHttps ? [basicSsl()] : []),
    visualizer({
      filename: 'dist/stats.html',
      open: false,
      gzipSize: true,
      brotliSize: true,
    })
  ],
  server: {
    port: 5173,
    // Enable network access when VITE_HOST=true
    ...(enableHost && { host: true }),
    // Allow specific hostnames when VITE_ALLOWED_HOSTS is set
    ...(allowedHosts.length > 0 && { allowedHosts }),
  },
  resolve: {
    dedupe: ['@codemirror/state', '@codemirror/view', '@codemirror/language'],
  },
  build: {
    target: 'esnext',
    outDir: 'dist',
    assetsDir: 'assets',
    sourcemap: false,
    cssCodeSplit: false,
    rollupOptions: {
      output: {
        inlineDynamicImports: true,
      }
    }
  },
}));
