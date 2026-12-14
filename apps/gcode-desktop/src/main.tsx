import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import "./index.css";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <ErrorBoundary
      fallback={
        <main className="flex h-screen flex-col items-center justify-center gap-3" role="alert">
          <p>界面发生错误。</p>
          <button type="button" className="underline" onClick={() => window.location.reload()}>
            重新加载
          </button>
        </main>
      }
    >
      <App />
    </ErrorBoundary>
  </React.StrictMode>
);
