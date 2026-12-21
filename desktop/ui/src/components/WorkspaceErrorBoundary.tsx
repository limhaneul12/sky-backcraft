import { Component, type ErrorInfo, type ReactNode } from 'react';
import { EmptyState } from '@/components/ui/Primitives';

interface Props {
  children: ReactNode;
}

interface State {
  error: Error | null;
}

/**
 * Keeps a render or effect error inside the workspace region. Without it React unmounts the whole
 * window, which also removes the top rail and its emergency stop.
 */
export class WorkspaceErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('workspace render failed', error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div role="alert" className="flex-1 min-h-0 overflow-y-auto p-6">
        <EmptyState
          title="이 화면을 표시하지 못했습니다"
          description={`화면을 그리는 중 오류가 발생했습니다. 긴급 정지와 다른 화면은 계속 사용할 수 있습니다. 오류 내용: ${error.message || error.name}`}
          action={
            <button
              type="button"
              onClick={() => this.setState({ error: null })}
              className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-caption"
            >
              다시 시도
            </button>
          }
        />
      </div>
    );
  }
}
