import { useMemo } from 'react';
import { renderMemoryMarkdown } from './memoryMarkdownRender';
import './MemoryMarkdown.css';

export function MemoryMarkdown({ text }: { text: string }) {
  const html = useMemo(() => renderMemoryMarkdown(text), [text]);
  return <div className="uc-memory-markdown bubble-selectable" dangerouslySetInnerHTML={{ __html: html }} />;
}
