export type DecimalString = string;

export type UtcTimestamp = string;

export type ContentHash = string;

export type CandleInterval = 'm1' | 'm5' | 'm15' | 'h1' | 'h4' | 'd1';

export type StrategyKind = 'OTHER';

export type JobStatus =
  | 'QUEUED'
  | 'RUNNING'
  | 'COMPLETED'
  | 'PARTIAL'
  | 'FAILED'
  | 'CANCELLED'
  | 'INTERRUPTED'
  | 'BLOCKED';

export type ModelStatus =
  | 'COMPLETED'
  | 'BLOCKED_DATA'
  | 'FAILED'
  | 'SKIPPED';

export type ValidationStatus = 'PASS' | 'FAIL' | 'NOT_RUN' | 'NOT_APPLICABLE';
