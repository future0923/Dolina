export async function invoke(tool, { title }) {
  if (tool !== "make_slug" || typeof title !== "string" || !title.length || title.length > 512) {
    throw new TypeError("Invalid title");
  }
  const slug = title.normalize("NFKC")
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-|-$/g, "");
  return { slug };
}
