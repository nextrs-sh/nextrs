import type { GetServerSideProps } from "next";
import { Show } from "../lib/show";

export const getServerSideProps: GetServerSideProps = async ({ locale }) => ({ props: { locale: locale ?? "" } });

export default function SecretPages({ locale }: { locale: string }) {
  return <Show kind="secret-pages" value={`top-secret|${locale}`} />;
}
