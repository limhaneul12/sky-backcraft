export type DecimalString = string;

export type UtcTimestamp = string;

export type ContentHash = string;

export type CandleInterval = 'm1' | 'm5' | 'm15' | 'h1' | 'h4' | 'd1';

export type StrategyKind =
  | 'S1'
  | 'S2'
  | 'S3'
  | 'S4'
  | 'S5'
  | 'BUY_AND_HOLD'
  | 'S1_COVERAGE_CONTROL'
  | 'OTHER';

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
  | 'BLOCKED_EVIDENCE'
  | 'BLOCKED_DATA'
  | 'FAILED'
  | 'SKIPPED';

export type ValidationStatus = 'PASS' | 'FAIL' | 'NOT_RUN' | 'NOT_APPLICABLE';
