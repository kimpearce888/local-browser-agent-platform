/** M11-03: the Studio design system — light-first, hairline borders,
 * soft-gray surfaces, per the Browser Use Cloud reference. */
import typography from "@tailwindcss/typography";

export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  darkMode: "class",
  theme: {
    extend: {
      colors: {
        canvas: "#ffffff",
        surface: "#fafafa",
        pill: "#f3f4f6",
        hairline: "#e5e7eb",
        ink: "#111827",
        muted: "#6b7280",
        accent: "#111827",
      },
      fontFamily: {
        sans: ["Inter", "system-ui", "-apple-system", "Segoe UI", "sans-serif"],
      },
      width: { sidebar: "240px" },
    },
  },
  plugins: [typography()],
};
