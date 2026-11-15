// Build-time fetch of the latest release metadata for the /download/ page.
//
// Writes src/data/release-latest.json when the GitHub API is reachable;
// otherwise the committed snapshot survives untouched, so a build without
// network or credentials (site Docker builds) still renders a page. The
// release workflow refreshes the snapshot after publishing.
//
// The repository is private, so unauthenticated reads are 404 by design:
// `gh api` (authed locally and on CI runners) is tried first, then a
// token-bearing fetch, then an anonymous fetch — the fallback chain ends
// at the committed snapshot either way.
//
// Two release shapes are supported: a release that carries
// release-info.json (0.6+, with commit, build_time and per-artifact
// sha256) and an older release whose artifact list is derived from the
// release assets alone (no sha256 — the .sha256 sidecar files carry it).
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const dataUrl = new URL('../src/data/release-latest.json', import.meta.url);
const repo = 'use-zio/zio';

const ghJson = (path, accept) =>
  execFileSync('gh', ['api', path, ...(accept ? ['-H', `Accept: ${accept}`] : [])], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });

const fetchJson = async (url, accept) => {
  const headers = {
    'user-agent': 'zio-site-build',
    accept: accept ?? 'application/vnd.github+json',
    ...(process.env.GITHUB_TOKEN ? { authorization: `Bearer ${process.env.GITHUB_TOKEN}` } : {}),
  };
  const response = await fetch(url, { headers });
  if (!response.ok) throw new Error(`${url} → ${response.status}`);
  return response.json();
};

// gh first (it carries the caller's auth); fall back to fetch with an
// optional token, then anonymously.
const getJson = (path, accept) => {
  try {
    return JSON.parse(ghJson(path, accept));
  } catch (ghError) {
    if (!process.env.GITHUB_TOKEN && !process.env.GH_TOKEN) {
      // No token at all: gh would fail for the same reason fetch would.
      throw ghError;
    }
    return fetchJson(`https://api.github.com/${path.replace(/^\//, '')}`, accept);
  }
};

try {
  const releases = await getJson(`/repos/${repo}/releases?per_page=10`);
  const latest = releases.find((release) => !release.draft);
  if (!latest) throw new Error('no published release');

  // Newer releases attach the machine-readable info file the release
  // workflow generates; older ones only have raw assets.
  const infoAsset = (latest.assets ?? []).find((asset) => asset.name === 'release-info.json');
  let info;
  if (infoAsset) {
    // Asset bodies download as octet-stream; gh routes that through the
    // same API path with an Accept header.
    info = await getJson(`/repos/${repo}/releases/assets/${infoAsset.id}`, 'application/octet-stream');
    info.published_at = latest.published_at;
  } else {
    info = {
      name: 'zio',
      version: latest.tag_name.replace(/^v/, ''),
      tag: latest.tag_name,
      published_at: latest.published_at,
      artifacts: (latest.assets ?? []).map((asset) => ({
        name: asset.name,
        bytes: asset.size,
        download: asset.browser_download_url,
      })),
    };
  }
  // 不写 fetched_at：快照内容只随 release 变化，CI 的 diff 判断才有效。
  writeFileSync(dataUrl, JSON.stringify(info, null, 2) + '\n');
  console.log(`release metadata: ${info.tag} (${info.artifacts?.length ?? 0} artifacts)`);
} catch (error) {
  console.warn(`release metadata fetch failed; keeping the committed snapshot: ${error.message}`);
}
