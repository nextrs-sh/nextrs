import Link from "next/link";

export function Nav() {
  return (
    <nav>
      <Link href="/" id="nav-home">home</Link>{" "}
      <Link href="/feed" id="nav-feed">feed</Link>{" "}
      <Link href="/shop/cat" id="nav-shop">shop</Link>{" "}
      <Link href="/deep/nested" id="nav-deep">deep</Link>{" "}
      <Link href="/docs/a/b" id="nav-docs">docs</Link>{" "}
      <Link href="/team" id="nav-team">team</Link>
    </nav>
  );
}
