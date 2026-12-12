/** Only for idempotent status reads; never retry a command, abort or server refusal. */
export function retryStartupRead(failureCount: number, error: unknown): boolean {
  return failureCount < 2 && error instanceof TypeError &&
    /^(?:Load failed|Failed to fetch|NetworkError when attempting to fetch resource\.?)$/i.test(error.message);
}
