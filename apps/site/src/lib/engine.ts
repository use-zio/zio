// Single place where the WASM engine is loaded. A relative
// './wasm/zio_core.js' silently breaks from any page not served out of the
// directory the path was written against (the agent page did exactly that),
// so the URL is always built from Astro's base prefix. Both pages import this
// and get one loader, one URL.
export interface ZioSession {
  eval(code: string): string;
}

export async function loadEngine(): Promise<ZioSession> {
  // Dynamic import is the documented exception here: the specifier is
  // runtime-selected (BASE_URL prefix) and points at a public/ asset the
  // bundler must not try to resolve or fingerprint at build time.
  // The join is explicit on both sides: BASE_URL is '/' when serving from the
  // domain root (concatenating gives '//wasm/…', which the browser reads as
  // protocol-relative and resolves to a bogus host), and it carries NO
  // trailing slash when `base` is a subpath (concatenating gives '/sitewasm').
  //
  // The wasm bundle is rebuilt with the engine on every commit, so the URL
  // carries the build commit as a cache-buster: a stale cached bundle would
  // silently run old language code (the 0.3 编程会话不持久 bug came from
  // exactly this).
  const base = document.querySelector('meta[name="zt-base"]')?.getAttribute('content')?.replace(/\/$/, '') ?? '';
  const commit = document.querySelector('meta[name="zt-commit"]')?.getAttribute('content') ?? null;
  const bust = commit ? `?v=${commit.slice(0, 12)}` : '?v=dev';
  const mod = await import(/* @vite-ignore */ `${base}/wasm/zio_core.js${bust}`);
  await mod.default(`${base}/wasm/zio_core.wasm${bust}`);
  return new mod.ZioSession();
}
