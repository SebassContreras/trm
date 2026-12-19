---
name: ui-ux-craft
description: >-
  Framework-agnostic UI/UX design, implementation, and audit system for crafting
  modern, human-feeling interfaces without "AI slop". Use when asked to "design a UI",
  "improve UI/UX", "redesign", "modernize", "make it look less generic", or review
  any web/app interface, layout, CSS, or design tokens. Do not use for module/ui-shared
  import boundary audits (use engineering-guard), backend/non-UI code, or writing
  E2E test suites (use testing-qa).
---

# UI/UX Craft (Framework-Agnostic)

Produce interfaces that feel intentionally crafted by a senior design engineer—never generic "AI slop". Adapt to the project's existing stack (vanilla HTML/CSS, CSS Variables, Tailwind, Vue, Svelte, Astro, React, Web Components, etc.) without forcing a specific framework.

For concrete CSS token templates, font pairings, and state patterns, see [craft-reference.md](./references/craft-reference.md).

## Modes

- **Mode 1 — Design & Build (Greenfield):** Establish aesthetic direction and design tokens first, then implement layout, components, micro-interactions, and all UX states.
- **Mode 2 — Redesign & Upgrade (Existing Repos):** Use when asked to improve, modernize, or redesign an existing app/UI (e.g., *"improve UI/UX"*, *"redesign"*, *"looks generic"*). Never stop at surface WCAG/padding tweaks while leaving colors, component hierarchy, and UX flows generic. Follow the **Existing-Repo Redesign Protocol** below.
- **Mode 3 — Audit Only (Read-Only):** Inspect existing markup/styles/components against the Anti-Slop Guardrails and Craft Standards and report concrete findings as `file[:line] — [category] issue → fix` ordered by severity without modifying files.

---

## 1. Aesthetic Direction (Before Writing Code)

Never default to a single template look. Pick an aesthetic that fits the product's domain and audience:
- **Precision Technical / Neo-Industrial** (dev tools, analytics, dashboards): near-black/deep-zinc or crisp off-white canvas, high information density, hairline borders, monospace data accents.
- **Editorial / Warm Paper** (publishing, portfolios, knowledge tools): warm stone/ivory neutrals, expressive serif display headings + clean sans body, generous margins, rule-based separation.
- **Swiss / Functional Minimal** (productivity, fintech, B2B): strict asymmetric grid, strong typographic hierarchy, monochrome base + single sharp signal accent.

Declare 4 upfront decisions before coding:
1. **Font pairing** (display/heading vs. body vs. monospace for data/IDs).
2. **Palette** (neutral ramp + **one** intentional primary accent + semantic states).
3. **Surface & depth strategy** (tonal shifts + hairline borders vs. subtle elevation).
4. **Layout structure** (grid rhythm, focal asymmetry, primary action per view).

---

### Existing-Repo Redesign Protocol (Mode 2)

When improving an existing codebase, agents often default to minimal, safe diffs (tweaking contrast, spacing, or `aria-*` attributes) while leaving the generic look and feel intact. Prevent this by following all 5 steps:

1. **Separate Technical Stack from Visual Legacy:** Keep the project's framework and styling engine (Tailwind, React Native `StyleSheet`, CSS Modules, etc.), but **do not** treat existing `DESIGN.md`, `tokens.ts`, `:root`, or flat component styles as untouchable when asked to improve the UI/UX—unless the target's `AGENTS.md` or brand guidelines explicitly mandate them (if so, preserve brand primitives or confirm with the user before replacing them).
2. **Locate & Migrate the Token Source of Truth:** Find where colors, surfaces, typography, radii, and theme providers are actually defined (`tokens.ts`, `tailwind.config.*`, `@theme`, `:root`, `ThemeProvider`, UI library variants). Update the source tokens directly *and* grep for hardcoded hex/utility colors that override or bypass them.
3. **Declare a "Before → After" Plan:** Before editing screens, state the 4 aesthetic decisions above **plus** the specific components (e.g., hero card, primary CTA, navigation, cards, forms) and UX flows that will be structurally upgraded—not just re-padded.
4. **Upgrade Components & Break Monotony:** Differentiate the primary focal element/action per view (e.g., hero surface, accent weight, elevation, asymmetric layout) from secondary lists or cards, and eliminate friction in core user flows.
5. **Verify Rendered Output:** Run project checks (`test`, `typecheck`, `lint`) and, whenever a dev server or browser/visual tool is available, inspect the rendered UI to confirm tokens and overrides actually took effect. If visual inspection was not possible, state that explicitly.

---

## 2. Anti-Slop Guardrails (Hard Bans)

Avoid these telltale AI-generated clichés:
1. **Cliché palettes:** Purple-to-cyan/indigo gradients, gradient hero text, or neon glows (`box-shadow` / `ring` halos).
2. **Symmetrical card spam:** 3 or 6 identical cards in a row with glassmorphism, glowing rounded icon boxes, bold title, and 2 lines of muted text.
3. **Default font monotony:** Unstyled `Inter`/`Roboto` for everything with default tracking and no typographic contrast.
4. **Border & shadow overload:** Wrapping every element in `1px` borders and heavy drop shadows. Cut borders by 50%—use whitespace and subtle background tints to group content.
5. **Centered pyramid & fake copy:** Stacking everything `text-align: center` with decorative emojis (`✨`, `🚀`) or generic filler (*"Streamline your workflow"*, *"John Doe"*). Use realistic, domain-specific copy and variable data lengths.

---

## 3. Craft & UX Standards

### Typography
- Pair a characterful display/grotesque heading font with a quiet, legible body font; use monospace (`tabular-nums`) for numbers, IDs, timestamps, and code.
- Apply **negative letter-spacing** (`-0.02em` to `-0.03em`) on large display headings (`>= 32px`), and slight positive tracking (`+0.05em` to `+0.08em`) on small uppercase labels.
- Keep a tight type scale (`1.125`–`1.25` ratio). Build hierarchy with weight (`500`/`600` vs `400`) and text contrast (`ink` vs `ink-muted`) rather than giant size jumps.

### Color & Surfaces
- **Grayscale first:** Validate hierarchy and contrast in monochrome before applying the single brand accent.
- Avoid pure `#000000` or harsh `#ffffff` backgrounds; use rich near-blacks (`#0a0a0b`, `#111113`) or warm off-whites (`#faf9f6`, `#f8f8f7`).
- Create depth via **3%–6% tonal surface steps** and decorative `1px` hairline borders (`8%–10%` opacity) rather than muddy drop shadows; reserve `>= 3:1` control borders (`--border-control`) for interactive inputs and focus boundaries.

### Spacing & Layout
- Lock all padding, gaps, and sizing to a **4px / 8px grid** (`4, 8, 12, 16, 24, 32, 48, 64`). Never use arbitrary off-grid values.
- Use proximity for grouping (`4px–8px` inside components, `24px+` between sections).
- Anchor text left; break horizontal monotony with asymmetric grids (e.g., 7/5 or 8/4 splits, uneven Bento spans) and consistent nested radii (`outer radius > inner radius`).

### Motion, Bundle & Interaction
- *"Often you don't need animations."* Use motion only to preserve spatial context or give tactile confirmation—never as decorative fluff.
- **Zero-bloat UI:** Prefer native CSS/View Transitions or already-installed UI utilities over adding heavy animation or component libraries.
- Keep UI transitions fast (`100ms–200ms` micro-states, `150ms–300ms` containers) with intentional easing (`cubic-bezier(0.22, 1, 0.36, 1)` or springs).
- Prefer subtle opacity/contrast shifts on hover; always respect `@media (prefers-reduced-motion: reduce)`.

### Complete UX States & Accessibility (WCAG 2.1/2.2 AA)
- **One primary action per view:** Make the primary CTA visually dominant over secondary/tertiary actions.
- **All states designed:** Cover `loading`, `empty`, and `error` / no-results states with concrete recovery paths (see the UX State Matrix in [craft-reference.md](./references/craft-reference.md)).
- **Direct microcopy:** Action-oriented labels (*"Save changes"*, *"Send reset link"*) instead of *"OK"* or *"Submit"*.
- **WCAG 2.1/2.2 AA:** Contrast `>= 4.5:1` (normal text) and `>= 3:1` (large text, icons, input borders); pointer targets `>= 24×24px` (`44px` preferred on touch); full keyboard navigation (`Tab` order); visible high-contrast `:focus-visible` rings never obscured by sticky headers/overlays; never convey state/errors by color alone.

---

## 4. Verification Checklist

Before finalizing any UI work:
- [ ] Zero banned AI clichés (no cliché gradients, no symmetric 3-card filler, no border/shadow bloat).
- [ ] Consistent CSS tokens / 4px–8px spacing rhythm and clear typographic hierarchy.
- [ ] All interactive states present (`hover`, `focus-visible`, `active`, `disabled`) + `loading`, `empty`, `error`.
- [ ] Keyboard-accessible and meets WCAG AA contrast ratios.
- [ ] Matches the project's actual stack and conventions.
- [ ] (Mode 2) Token source of truth migrated, hardcoded overrides cleaned up, and rendered UI visually verified (or explicitly noted if not).
