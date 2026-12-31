import { useEffect, useState } from 'react';
import { ImagePlus } from 'lucide-react';
import { readImageDataUrl, openExternalPath } from '../../api/client';
import type { OfficeImageAttachment } from '../../api/types';

export function BubbleImageItem({
  img,
  onPreview,
}: {
  img: OfficeImageAttachment;
  onPreview: (src: string, path: string, name: string) => void;
}) {
  const [src, setSrc] = useState<string | null>(img.dataUrl ?? null);

  useEffect(() => {
    if (img.dataUrl) {
      setSrc(img.dataUrl);
      return;
    }
    let cancelled = false;
    readImageDataUrl(img.path).then((url) => {
      if (!cancelled && url) setSrc(url);
    });
    return () => {
      cancelled = true;
    };
  }, [img.dataUrl, img.path]);

  if (!src) {
    return (
      <button
        type="button"
        className="ghost-btn"
        style={{ fontSize: 11.5, padding: '6px 10px' }}
        onClick={() => void openExternalPath(img.path)}
        title={img.name}
      >
        <ImagePlus size={12} />
        <span>{img.name}</span>
      </button>
    );
  }

  return (
    <button
      type="button"
      onClick={() => onPreview(src, img.path, img.name)}
      title={img.name}
      style={{
        padding: 0,
        borderRadius: 'var(--radius-control)',
        overflow: 'hidden',
        border: '1px solid var(--border-glass)',
        background: 'var(--surface-subtle)',
        cursor: 'zoom-in',
        maxWidth: 260,
        maxHeight: 200,
        display: 'block',
      }}
    >
      <img
        src={src}
        alt={img.name}
        style={{
          display: 'block',
          maxWidth: 260,
          maxHeight: 200,
          objectFit: 'cover',
        }}
      />
    </button>
  );
}
