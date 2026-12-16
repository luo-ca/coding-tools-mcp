export const MIN_PORT = 1;
export const MAX_PORT = 65535;

const PROXY_URL_PATTERN = /^(https?|socks5h?):\/\//i;

export function isValidPort(value: unknown): boolean {
  const port = Number(value);
  return Number.isInteger(port) && port >= MIN_PORT && port <= MAX_PORT;
}

export function isValidProxyUrl(value: string): boolean {
  return PROXY_URL_PATTERN.test(value.trim());
}

const HOSTNAME_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i;
const HOSTNAME_FORBIDDEN = /[:/\s]/;

/**
 * Public hostname for a Cloudflare named tunnel: bare domain only.
 * Rejects schemes, ports, paths and single-label hosts so a typo fails before
 * cloudflared spends 45s waiting for edge registration.
 */
export function isValidHostname(value: string): boolean {
  const host = value.trim();
  if (!host || host.length > 253) return false;
  if (HOSTNAME_FORBIDDEN.test(host)) return false;
  const labels = host.split(".");
  if (labels.length < 2) return false;
  return labels.every((label) => HOSTNAME_LABEL.test(label));
}
