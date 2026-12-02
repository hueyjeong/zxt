export function parseWindow(text: string): number | null {
  const match = /^(\d+)([KM]?)$/i.exec(text.trim());
  if (!match) return null;
  const suffix = match[2].toUpperCase();
  const tokens = Number(match[1]) * (suffix === "M" ? 1_000_000 : suffix === "K" ? 1_000 : 1);
  return tokens >= 1 && tokens <= 100_000_000 ? tokens : null;
}

/** 토큰 수의 짧은 표기다. 윈도우가 1024의 배수이고 1000의 배수가 아니면 1024 단위로 쓴다. */
export function shortTokens(n: number, window = n): string {
  const k = window % 1024 === 0 && window % 1000 !== 0 ? 1024 : 1000;
  const m = k * k;
  if (n < k) return String(n);
  if (n >= m) return `${Math.round(n * 100 / m) / 100}M`;
  if (n < 100 * k) return `${Math.round(n * 10 / k) / 10}K`;
  return `${Math.round(n / k)}K`;
}

export function formatTokens(used: number, window: number): string {
  return `${shortTokens(used, window)}/${shortTokens(window)}`;
}
