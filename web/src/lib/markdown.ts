import MarkdownIt from "markdown-it";

const md = new MarkdownIt({
  html: false,
  linkify: true,
  breaks: true,
  typographer: false,
});

// Strict URL allow-list: block javascript:, data:, vbscript:, and protocol-relative (//, /\, /%2f, /%5c) URLs.
const SAFE_URL = /^(https?:\/\/|mailto:|\/(?![/\\]|%2f|%5c)|#)/i;
md.validateLink = (url: string) => {
  const trimmed = url.trim();
  return SAFE_URL.test(trimmed);
};

const defaultLinkOpen =
  md.renderer.rules.link_open ??
  ((tokens, idx, options, _env, self) => self.renderToken(tokens, idx, options));

md.renderer.rules.link_open = (tokens, idx, options, env, self) => {
  tokens[idx].attrSet("target", "_blank");
  tokens[idx].attrSet("rel", "noopener noreferrer");
  return defaultLinkOpen(tokens, idx, options, env, self);
};

/**
 * Renders untrusted agent Markdown into safe HTML (`html: false`, safe URL schemes only).
 * Combined with strict CSP (`script-src 'self'`), raw HTML tags are always escaped.
 */
export function renderSafeMarkdown(source: string): string {
  return md.render(source);
}
