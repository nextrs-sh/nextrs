"use client";

import { useRouter } from "next/navigation";

export function Close() {
  const router = useRouter();
  return (
    <button id="close" onClick={() => router.back()}>
      close
    </button>
  );
}
