export function parseDiffHunkHeader(header: string) {
  const match = /^@@\s*-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s*@@/.exec(header)
  if (!match) return null
  return {
    oldStart: Number(match[1]),
    oldCount: Number(match[2] ?? 1),
    newStart: Number(match[3]),
    newCount: Number(match[4] ?? 1),
  }
}

/** Classify a line already known to be in a hunk. Only the first prefix character is structural. */
export function diffHunkLineKind(line: string): 'added' | 'removed' | 'context' | null {
  switch (line[0]) {
    case '+':
      return 'added'
    case '-':
      return 'removed'
    case ' ':
    case '\t':
      return 'context'
    default:
      return null
  }
}
