# UI/UX Craft Reference

Framework-agnostic tokens, pairings, and UX state patterns to pair with [SKILL.md](../SKILL.md).

## 1. Starter CSS Token Architecture

Adapt values to the chosen aesthetic direction; keep the semantic token structure:

```css
:root {
  /* Surfaces (Light - Warm Paper example) */
  --bg-canvas: #faf9f6;
  --bg-surface: #fdfcfa;
  --bg-subtle: #f2f0eb;

  /* Ink (WCAG AA >= 4.5:1 verified against --bg-canvas / --bg-surface) */
  --ink-primary: #141413;
  --ink-secondary: #575652;
  --ink-muted: #6b6963;

  /* Borders: hairlines for decorative separation; --border-control >= 3:1 for inputs */
  --border-subtle: rgba(20, 20, 19, 0.08);
  --border-strong: rgba(20, 20, 19, 0.16);
  --border-control: #8c8a84;

  /* Single Intentional Accent */
  --accent: #0f62fe;
  --accent-ink: #ffffff;

  /* Semantic (>= 4.5:1 on light canvas/surface) */
  --status-success: #198038;
  --status-warning: #8a6100;
  --status-danger: #da1e28;

  /* Spacing (4px / 8px rhythm) */
  --space-1: 4px;
  --space-2: 8px;
  --space-3: 12px;
  --space-4: 16px;
  --space-6: 24px;
  --space-8: 32px;
  --space-12: 48px;
  --space-16: 64px;

  /* Radii (4px/8px grid, outer > inner) */
  --radius-sm: 4px;
  --radius-md: 8px;
  --radius-lg: 16px;

  /* Motion */
  --ease-out: cubic-bezier(0.22, 1, 0.36, 1);
  --duration-fast: 150ms;
  --duration-base: 220ms;
}

[data-theme="dark"] {
  /* Surfaces (Dark - Precision Technical example: 3-6% tonal steps) */
  --bg-canvas: #0a0a0b;
  --bg-surface: #121316;
  --bg-subtle: #1a1b1f;

  --ink-primary: #f5f6f8;
  --ink-secondary: #a1a5b0;
  --ink-muted: #8b90a0;

  --border-subtle: rgba(255, 255, 255, 0.08);
  --border-strong: rgba(255, 255, 255, 0.16);
  --border-control: #6c7280;

  --accent: #4589ff;
  --accent-ink: #0a0a0b;
}
```

## 2. Font Pairing & Tracking Rules

| Aesthetic | Display / Headings | Body | Mono / Data |
| :--- | :--- | :--- | :--- |
| **Editorial / Warm** | `Instrument Serif` or `Fraunces` | `Plus Jakarta Sans` or `DM Sans` | `JetBrains Mono` |
| **Precision Technical** | `Geist` or `Satoshi` | `Inter` (with `cv01`, `ss03`) or `Geist` | `Geist Mono` or `Berkeley Mono` |
| **Swiss / Functional** | `Space Grotesk` or `Syne` | `IBM Plex Sans` or `Manrope` | `IBM Plex Mono` |

```css
.display-title {
  letter-spacing: -0.03em;
  line-height: 1.08;
  text-wrap: balance;
}

.micro-label {
  font-size: 0.75rem;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
}

.metric-value {
  font-variant-numeric: tabular-nums;
}
```

## 3. Accessibility & Motion Baselines

```css
:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}

@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after {
    animation-duration: 0.01ms !important;
    animation-iteration-count: 1 !important;
    transition-duration: 0.01ms !important;
  }
}
```

## 4. UX State Matrix

| State | Rule |
| :--- | :--- |
| **Loading (<100ms)** | No spinner; render directly. |
| **Loading (0.1–1s)** | Subtle inline indicator inside the triggering control; preserve layout. |
| **Loading (>1s)** | Layout-matched skeleton placeholders (`aria-busy="true"`). |
| **Empty (First use / Cleared)** | Concise title + 1-line explanation + **1 primary CTA**. |
| **Error / No results** | Plain-language cause + concrete recovery action (Retry / Clear filters); never rely on red border alone (include icon + text). |
