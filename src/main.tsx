import React from "react";
import ReactDOM from "react-dom/client";
import "./global.css";
import { startScrollbarAutoHide } from "./utils/scrollbarAutoHide";

async function bootstrap() {
  startScrollbarAutoHide();
  const { default: Root } = await import("./App");
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <Root />
    </React.StrictMode>
  );
}

bootstrap();
