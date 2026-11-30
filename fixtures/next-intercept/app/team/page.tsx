import Link from "next/link";

export default function Team() {
  return (
    <section id="team">
      <h1>Team</h1>
      <Link href="/team/alice" id="team-alice">alice</Link>
    </section>
  );
}
