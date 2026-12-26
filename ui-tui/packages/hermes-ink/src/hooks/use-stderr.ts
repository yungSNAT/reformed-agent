// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { useMemo } from 'react'
export type StderrHandle = {
  stderr: NodeJS.WriteStream
  write: (data: string) => boolean
}

export default function useStderr(): StderrHandle {
  return useMemo(
    () => ({
      stderr: process.stderr,
      write: data => process.stderr.write(data)
    }),
    []
  )
}
