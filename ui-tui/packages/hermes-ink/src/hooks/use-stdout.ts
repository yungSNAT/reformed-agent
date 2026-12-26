// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { useMemo } from 'react'
export type StdoutHandle = {
  stdout: NodeJS.WriteStream
  write: (data: string) => boolean
}

export default function useStdout(): StdoutHandle {
  return useMemo(
    () => ({
      stdout: process.stdout,
      write: data => process.stdout.write(data)
    }),
    []
  )
}
