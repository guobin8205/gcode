import { Component, Suspense, type ErrorInfo, type ReactNode } from "react";

interface ErrorBoundaryProps {
  children: ReactNode;
  fallback: ReactNode;
}

export class ErrorBoundary extends Component<ErrorBoundaryProps, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("桌面界面渲染失败", error, info.componentStack);
  }

  render() {
    return this.state.failed ? this.props.fallback : this.props.children;
  }
}

export function PanelBoundary({
  children,
  onClose,
}: {
  children: ReactNode;
  onClose: () => void;
}) {
  return (
    <ErrorBoundary
      fallback={
        <div className="z-50 flex items-center gap-3 p-3" role="alert">
          <span>面板加载失败。</span>
          <button type="button" className="underline" onClick={onClose}>关闭面板</button>
        </div>
      }
    >
      <Suspense fallback={<div className="p-3" role="status">正在加载面板…</div>}>
        {children}
      </Suspense>
    </ErrorBoundary>
  );
}
