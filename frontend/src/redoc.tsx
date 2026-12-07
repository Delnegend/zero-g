import { createRoot } from "react-dom/client";
import { RedocStandalone } from "redoc";

const root = document.getElementById("redoc");
if (root) {
  createRoot(root).render(<RedocStandalone specUrl="/api/openapi.json" />);
}
