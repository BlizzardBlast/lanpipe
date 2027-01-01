import { Component, type ComponentChildren } from "preact";

interface ErrorBoundaryProps {
  children: ComponentChildren;
}

interface ErrorBoundaryState {
  hasError: boolean;
}

/**
 * Lightweight root Error Boundary preventing unexpected runtime errors from leaving
 * users with a blank page.
 */
export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  override state: ErrorBoundaryState = { hasError: false };

  static override getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true };
  }

  override render() {
    if (this.state.hasError) {
      return (
        <main class="content">
          <div class="empty-state" role="alert">
            <h1>Something went wrong</h1>
            <p>Reload the page to reconnect to the lanpipe session.</p>
            <button type="button" class="btn btn-primary" onClick={() => window.location.reload()}>
              Reload
            </button>
          </div>
        </main>
      );
    }
    return this.props.children;
  }
}
