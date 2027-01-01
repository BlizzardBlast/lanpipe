import { render } from "preact";
import { App } from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { THEME_STORAGE_KEY } from "./utils/useTheme";
import "./styles/app.css";

// Apply stored theme synchronously before initial paint to prevent theme FOUC.
try {
  const stored = window.localStorage.getItem(THEME_STORAGE_KEY);
  if (stored === "light" || stored === "dark") {
    document.documentElement.setAttribute("data-theme", stored);
  }
} catch {
  // Ignore storage restrictions
}

const root = document.getElementById("app");
if (root) {
  render(
    <ErrorBoundary>
      <App />
    </ErrorBoundary>,
    root,
  );
}
