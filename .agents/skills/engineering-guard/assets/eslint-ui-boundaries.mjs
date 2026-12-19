// Deterministic boundary rule (ESLint flat config snippet).
// Blocks importing raw UI primitives outside `src/ui/**` so app code must
// compose components from `src/shared/**`. Adapt paths and package names.

export const uiBoundaryRule = {
  files: ["src/**/*.{ts,tsx,js,jsx}"],
  ignores: ["src/ui/**"],
  rules: {
    "no-restricted-imports": [
      "error",
      {
        paths: [
          {
            name: "@radix-ui/react-dialog",
            message: "Use a composed component from src/shared/ instead of raw primitives outside src/ui/.",
          },
        ],
        patterns: [
          {
            group: ["@radix-ui/*", "@headlessui/*", "@/components/primitives/*"],
            message: "Raw UI primitives may only be imported inside src/ui/.",
          },
        ],
      },
    ],
  },
};
