import { cookies } from "next/headers";
import { like } from "./actions";

export default async function Actions() {
  const liked = (await cookies()).get("liked")?.value ?? "";
  return (
    <form action={like} id="like-form">
      <input type="hidden" name="id" value="7" />
      <p id="liked">liked:{liked}</p>
      <button type="submit" id="like">like</button>
    </form>
  );
}
