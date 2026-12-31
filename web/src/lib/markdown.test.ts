import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { renderSafeMarkdown } from "./markdown.ts";

describe("renderSafeMarkdown", () => {
  it("escapes raw HTML and script injection payloads", () => {
    const scriptHtml = renderSafeMarkdown("<script>alert(1)</script>");
    assert.ok(!scriptHtml.includes("<script"), scriptHtml);
    assert.ok(scriptHtml.includes("&lt;script&gt;"), scriptHtml);

    const imgHtml = renderSafeMarkdown("<img src=x onerror=alert(1)>");
    assert.ok(!imgHtml.includes("<img"), imgHtml);
    assert.ok(imgHtml.includes("&lt;img"), imgHtml);

    const svgHtml = renderSafeMarkdown("<svg onload=alert(1)></svg>");
    assert.ok(!svgHtml.includes("<svg"), svgHtml);
    assert.ok(svgHtml.includes("&lt;svg"), svgHtml);
  });

  it("blocks unsafe URL schemes and protocol-relative URLs", () => {
    const dangerous = [
      "[click](javascript:alert(1))",
      "[click](JAVASCRIPT:alert(1))",
      "[data](data:text/html,<script>alert(1)</script>)",
      "[vb](vbscript:msgbox(1))",
      "[proto](//evil.example/phish)",
      "[backslash](/\\evil.example/phish)",
    ];
    for (const md of dangerous) {
      const out = renderSafeMarkdown(md);
      assert.ok(!out.includes("<a "), `expected blocked link for ${md}, got ${out}`);
    }
  });

  it("allows safe links with target=_blank and rel=noopener noreferrer", () => {
    const safe = [
      ["[docs](https://example.com/a)", "https://example.com/a"],
      ["[mail](mailto:user@example.com)", "mailto:user@example.com"],
      ["[rel](/panes/1)", "/panes/1"],
      ["[frag](#top)", "#top"],
    ];
    for (const [md, href] of safe) {
      const out = renderSafeMarkdown(md);
      assert.ok(out.includes(`href="${href}"`), out);
      assert.ok(out.includes('target="_blank"'), out);
      assert.ok(out.includes('rel="noopener noreferrer"'), out);
    }
  });
});
