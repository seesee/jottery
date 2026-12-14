import { describe, it, expect } from 'vitest';
import { renderHelpMarkdown } from './helpMarkdown';
import { defaultDocumentation } from '../docs';

describe('renderHelpMarkdown', () => {
  it('shows markup in an unlabelled code fence as text', () => {
    const html = renderHelpMarkdown('```\n<b>bold</b> & <img src=x onerror=alert(1)>\n```');

    expect(html).toContain('&lt;b&gt;bold&lt;/b&gt; &amp; &lt;img');
    expect(html).not.toContain('<b>');
    expect(html).not.toContain('<img');
  });

  it('removes script and event handlers from inline HTML', () => {
    const html = renderHelpMarkdown('Text <img src="x" onerror="alert(1)"> <script>alert(1)</script>');

    expect(html).not.toContain('onerror');
    expect(html).not.toContain('<script');
  });

  it('drops a javascript: link but keeps its text', () => {
    const html = renderHelpMarkdown('[click](javascript:alert(1))');

    expect(html).not.toContain('javascript:');
    expect(html).toContain('click');
  });

  it('cannot break out of an attribute through a link address', () => {
    const html = renderHelpMarkdown('[x](https://example.com/"onmouseover="alert(1))');

    expect(html).not.toMatch(/\sonmouseover=/);
  });

  it('keeps heading ids, so the contents links still work', () => {
    const html = renderHelpMarkdown('## Search Syntax\n\n[Go](#search-syntax)');

    expect(html).toContain('<h2 id="search-syntax" class="scroll-mt-4">Search Syntax</h2>');
    expect(html).toContain('href="#search-syntax"');
  });

  it('opens outside links in a new tab without an opener', () => {
    const html = renderHelpMarkdown('[site](https://example.com)');

    expect(html).toContain('target="_blank"');
    expect(html).toContain('rel="noopener noreferrer"');
  });

  it('highlights a fence in a known language', () => {
    const html = renderHelpMarkdown('```json\n{"a": 1}\n```');

    expect(html).toContain('class="language-json"');
    expect(html).toContain('hljs-');
  });

  it('renders the bundled help with every heading id intact', () => {
    const html = renderHelpMarkdown(defaultDocumentation);
    let inFence = false;
    const headings = defaultDocumentation.split('\n').filter(line => {
      if (line.startsWith('```')) inFence = !inFence;
      return !inFence && /^#{1,6} /.test(line);
    }).length;

    expect((html.match(/<h[1-6] id="[\w-]+"/g) ?? []).length).toBe(headings);
  });
});
