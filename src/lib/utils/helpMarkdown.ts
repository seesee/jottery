/**
 * Renders the bundled help text (src/lib/docs) for the documentation modal.
 *
 * The help is ours, but it is still Markdown turned into live HTML, so it follows
 * the same rule as note previews: values are escaped where they are interpolated,
 * and the whole string goes through sanitiseHtml as the last step.
 */

import { Marked, type Tokens } from 'marked';
import { getHljsInstance } from './syntaxHighlighter';
import { escapeAttribute, escapeHtml, sanitiseHtml } from './htmlSanitiser';

/** The anchor id for a heading, and for a `#link` to one */
export function headingAnchorId(text: string): string {
  return text.toLowerCase()
    .replace(/[^\w\s-]/g, '')  // Remove special characters
    .replace(/\s+/g, '-')       // Replace spaces with hyphens
    .replace(/-+/g, '-')        // Collapse multiple hyphens
    .replace(/^-|-$/g, '');     // Trim leading/trailing hyphens
}

const LINK_CLASS = 'text-blue-600 dark:text-blue-400 hover:underline';

const helpMarked = new Marked({
  breaks: true,
  gfm: true,
  renderer: {
    // Syntax highlighting for code blocks in a language hljs knows
    code({ text, lang }: Tokens.Code) {
      const hljs = getHljsInstance();
      if (lang && hljs.getLanguage(lang)) {
        const highlighted = hljs.highlight(text, { language: lang }).value;
        return `<pre class="hljs rounded-lg p-4 overflow-x-auto"><code class="language-${escapeAttribute(lang)}">${highlighted}</code></pre>`;
      }
      return `<pre class="bg-gray-100 dark:bg-gray-900 rounded-lg p-4 overflow-x-auto"><code>${escapeHtml(text)}</code></pre>`;
    },

    // Ids on headings, for the contents links
    heading({ text, depth, tokens }: Tokens.Heading) {
      const id = headingAnchorId(text);
      return `<h${depth} id="${escapeAttribute(id)}" class="scroll-mt-4">${this.parser.parseInline(tokens)}</h${depth}>`;
    },

    link({ href, tokens }: Tokens.Link) {
      const text = this.parser.parseInline(tokens);
      if (href.startsWith('#')) {
        return `<a href="${escapeAttribute(href)}" class="${LINK_CLASS}">${text}</a>`;
      }
      return `<a href="${escapeAttribute(href)}" target="_blank" rel="noopener noreferrer" class="${LINK_CLASS}">${text}</a>`;
    },
  },
});

/** Help Markdown as sanitised HTML, ready for {@html} */
export function renderHelpMarkdown(markdown: string): string {
  return sanitiseHtml(helpMarked.parse(markdown, { async: false }));
}
