import { invalidate } from "./actions";

export default function Page() {
  return (
    <main>
      {["updateTag", "revalidateTag", "revalidatePath"].map((how) => (
        <form action={invalidate} key={how}>
          <input type="hidden" name="how" value={how} />
          <input name="target" />
          <button type="submit" id={how}>{how}</button>
        </form>
      ))}
    </main>
  );
}
