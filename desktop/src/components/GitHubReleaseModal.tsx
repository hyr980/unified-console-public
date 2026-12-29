import { useEffect, useRef, useState } from 'react';
import {
  fetchGitHubReleaseTags,
  openExternalUrl,
  pickReleaseAssets,
  publishGitHubRelease,
  type GitHubReleasePreview,
} from '../api/client';
import { GitModal } from './GitPanels';
import { UcGlassSelect } from './UcGlassSelect';

function filename(path: string): string {
  return path.split(/[\\/]/).at(-1) || path;
}

export function GitHubReleaseModal({ owner, name, login, onClose }: {
  owner: string;
  name: string;
  login: string;
  onClose: () => void;
}) {
  const [tags, setTags] = useState<string[]>([]);
  const [loading, setLoading] = useState(true);
  const [tag, setTag] = useState('');
  const [title, setTitle] = useState('');
  const [notes, setNotes] = useState('');
  const [assets, setAssets] = useState<string[]>([]);
  const assetsRef = useRef<string[]>([]);
  assetsRef.current = assets;
  const [preview, setPreview] = useState<GitHubReleasePreview | null>(null);
  const [publishing, setPublishing] = useState(false);
  const [picking, setPicking] = useState(false);
  const [error, setError] = useState('');
  const [publishedUrl, setPublishedUrl] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const repo = `${owner}/${name}`;

  useEffect(() => {
    let active = true;
    setLoading(true);
    setTags([]);
    setError('');
    void fetchGitHubReleaseTags(owner, name).then((result) => {
      if (!active) return;
      setLoading(false);
      if (result.ok) setTags(result.tags);
      else setError(result.error);
    }).catch(() => {
      if (!active) return;
      setLoading(false);
      setError('无法读取远端标签');
    });
    return () => { active = false; };
  }, [owner, name, refresh]);

  async function addAssets() {
    if (picking) return;
    setPicking(true);
    setError('');
    try {
      const files = await pickReleaseAssets();
      const next = [...new Set([...assetsRef.current, ...files])];
      if (next.length > 20) setError('最多可选择 20 个附件');
      else if (new Set(next.map((path) => filename(path).toLowerCase())).size !== next.length) {
        setError('有同名附件，请重命名后再选');
      } else {
        setAssets(next);
      }
    } catch (error) {
      setError(error instanceof Error ? error.message : '无法打开文件选择器');
    } finally {
      setPicking(false);
    }
  }

  const accountChanged = preview !== null && preview.login !== login;

  async function publish() {
    if (!preview || publishing) return;
    if (preview.login !== login) {
      setError('GitHub 账号已切换，请返回编辑后重新预览');
      return;
    }
    setPublishing(true);
    setError('');
    try {
      const result = await publishGitHubRelease(preview);
      if (result.ok && result.url) setPublishedUrl(result.url);
      else setError(result.ok ? '未收到发布地址，请先查看 GitHub 发布列表' : result.error);
    } catch {
      setError('发布结果未知，请先查看 GitHub 发布列表');
    } finally {
      setPublishing(false);
    }
  }

  return (
    <GitModal title={publishedUrl ? '版本已发布' : preview ? '确认发布版本' : '发布版本'}
      subtitle={`${repo} · @${login}`} width={520} dismissable={!publishing && !picking} onClose={onClose}>
      {publishedUrl ? (
        <div className="enter-swap">
          <button type="button" className="primary-btn" onClick={() => void openExternalUrl(publishedUrl)}>
            查看 GitHub Release
          </button>
        </div>
      ) : preview ? (
        <div className="enter-swap">
          <div className="git-release-preview">
            <strong>{preview.title}</strong>
            <span className="mono">{preview.tag}</span>
            <p>{preview.notes || '无更新说明'}</p>
            {preview.assets.length > 0 && <ul>{preview.assets.map((path) => <li key={path}>{filename(path)}</li>)}</ul>}
          </div>
          {accountChanged && (
            <p className="git-tag-error" role="alert">
              GitHub 账号已由 @{preview.login} 切换为 @{login}，请返回编辑后重新预览。
            </p>
          )}
          {error && <p className="git-tag-error" role="alert">{error}</p>}
          {error && <button type="button" className="ghost-btn" onClick={() => void openExternalUrl(`https://github.com/${repo}/releases`)}>
            查看 GitHub 发布列表
          </button>}
          <div className="git-tag-actions">
            <button type="button" className="ghost-btn" disabled={publishing} onClick={() => { setPreview(null); setError(''); }}>返回编辑</button>
            <button type="button" className="primary-btn" disabled={publishing || accountChanged} onClick={() => void publish()}>
              {publishing ? '发布中…' : '确认发布'}
            </button>
          </div>
        </div>
      ) : (
        <form className="git-release-fields enter-swap" onSubmit={(event) => {
          event.preventDefault();
          if (!tag || loading || picking || !tags.includes(tag)) return;
          setError('');
          setPreview({ owner, name, login, tag, title: title.trim() || tag, notes, assets: [...assets] });
        }}>
          <div className="git-tag-field">
            <span>远端标签</span>
            <UcGlassSelect
              ariaLabel="远端标签"
              mono
              value={tag}
              disabled={loading || !tags.length}
              options={[
                { value: '', label: loading ? '加载中…' : tags.length ? '选择标签' : '暂无可用远端标签' },
                ...tags.map((value) => ({ value, label: value })),
              ]}
              onChange={setTag}
            />
          </div>
          {tags.length === 100 && <div className="git-release-limit">显示最近 100 个远端标签</div>}
          {error && <div role="alert" className="git-tag-error">{error}</div>}
          {!loading && !tags.length && <button type="button" className="ghost-btn" onClick={() => setRefresh((value) => value + 1)}>重新读取标签</button>}
          <label className="git-tag-field">标题<input value={title} placeholder={tag || '沿用标签名'} maxLength={255} onChange={(event) => setTitle(event.target.value)} /></label>
          <label className="git-tag-field">更新说明<textarea value={notes} rows={5} maxLength={5000} onChange={(event) => setNotes(event.target.value)} /></label>
          {!!assets.length && <ul className="git-release-assets">{assets.map((path) => (
            <li key={path}><span title={path}>{filename(path)}</span>
              <button type="button" className="ghost-btn" disabled={picking} aria-label={`移除 ${filename(path)}`} onClick={() => setAssets((old) => old.filter((item) => item !== path))}>移除</button>
            </li>
          ))}</ul>}
          <div className="git-tag-actions">
            <button type="button" className="ghost-btn" disabled={picking} onClick={() => void addAssets()}>选附件</button>
            <button type="submit" className="primary-btn" disabled={!tags.includes(tag) || loading || picking}>预览发布</button>
          </div>
        </form>
      )}
    </GitModal>
  );
}
