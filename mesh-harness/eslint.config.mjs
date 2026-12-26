import tseslint from "typescript-eslint";

export default tseslint.config(
  { ignores: ["**/dist/**", "**/node_modules/**", ".harness/**", ".opencode/**", "**/*.mjs", "**/*.js", "docs/**"] },
  ...tseslint.configs.recommended,
  {
    rules: {
      // Tests and adapters read loose JSON from outside; checked by zod where it matters.
      "@typescript-eslint/no-explicit-any": "off",
      "@typescript-eslint/no-unused-vars": ["error", { argsIgnorePattern: "^_", varsIgnorePattern: "^_", caughtErrors: "none" }],
    },
  },
);
