import { useEffect, useState } from "react";

/** The time, re-rendering every `ms`: for countdowns and elapsed times. */
export function useNow(ms: number) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}
