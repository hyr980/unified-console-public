import MarkdownIt from 'markdown-it';

// Memory may contain untrusted transcripts. Render Markdown, not executable HTML.
// No remote images, active links, or resource requests from a memory record.
const markdown = new MarkdownIt({ html: false, linkify: false, breaks: true });
markdown.renderer.rules.link_open = () => '<span class="uc-memory-link">';
markdown.renderer.rules.link_close = () => '</span>';
markdown.renderer.rules.image = (tokens, idx) => {
  const alt = markdown.utils.escapeHtml(tokens[idx].content || '图片');
  return '<span class="uc-memory-link">[图片：' + alt + ']</span>';
};

export function renderMemoryMarkdown(text: string) { return markdown.render(text); }
