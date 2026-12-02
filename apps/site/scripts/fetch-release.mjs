// Build-time fetch of the latest release metadata for the /download/ page.
//
// Writes src/data/release-latest.json when the GitHub API is reachable;
// otherwise the committed snapshot survives untouched, so a build without
// network still renders a page. The release-info.json asset identifies releases
// produced by the current workflow.
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const dataUrl = new URL('../src/data/release-latest.json', import.meta.url);
const repo = 'use-zio/zio';

const ghJson = (path) =>
  execFileSync('gh', ['api', path], {
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });

const fetchJson = async (url, token) => {
  const headers = {
    'user-agent': 'zio-site-build',
    accept: 'application/json',
    ...(token ? { authorization: `Bearer ${token}` } : {}),
  };
  const response = await fetch(url, { headers, signal: AbortSignal.timeout(10000) });
  if (!response.ok) throw new Error(`${url} → ${response.status}`);
  return response.json();
};

// gh first (it carries the caller's auth); fall back to fetch with an
// optional token, then anonymously.
const getJson = (path) => {
  try {
    return JSON.parse(ghJson(path));
  } catch {
    return fetchJson(`https://api.github.com${path}`, process.env.GH_TOKEN || process.env.GITHUB_TOKEN);
  }
};

try {
  const releases = await getJson(`/repos/${repo}/releases?per_page=10`);
  const latest = releases.find((release) => !release.draft &&
    release.assets.some((asset) => asset.name === 'release-info.json'));
  if (!latest) {
    writeFileSync(dataUrl, 'null\n');
  } else {
    const assets = new Map(latest.assets.map((asset) => [asset.name, asset]));
    const manifest = assets.get('release-info.json');
    const info = await fetchJson(manifest.browser_download_url);
    if (info.tag !== latest.tag_name) throw new Error('release manifest tag mismatch');
    info.published_at = latest.published_at;
    info.artifacts = info.artifacts.filter(({ name }) => assets.has(name)).map((artifact) => ({
      ...artifact,
      download: assets.get(artifact.name).browser_download_url,
    }));
    writeFileSync(dataUrl, JSON.stringify(info, null, 2) + '\n');
    console.log(`release metadata: ${info.tag} (${info.artifacts.length} artifacts)`);
  }
} catch (error) {
  console.warn(`release metadata fetch failed; keeping the committed snapshot: ${error.message}`);
}
