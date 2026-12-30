import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import TagTreeExplorer from "./TagTreeExplorer.svelte";

afterEach(() => cleanup());

describe("TagTreeExplorer accessibility & theming", () => {
  const tree = {
    id: "root-1",
    rawType: "Document",
    kind: "document",
    altTextPreview: "Main document",
    languagePreview: "tr",
    children: [
      { id: "child-1", rawType: "P", kind: "paragraph", children: [] },
    ],
  };

  it("renders expand and select as sibling buttons without nested interactive controls or hardcoded dark text", async () => {
    const onnodeSelected = vi.fn();
    const { container, getByRole, getByText, queryByText } = render(TagTreeExplorer, {
      props: { node: tree, isRoot: true, onnodeSelected },
    });

    expect(container.querySelector('[role="button"] button')).toBeNull();
    expect(container.querySelector("button button")).toBeNull();
    expect(container.innerHTML).not.toContain("text-gray-300");

    const toggleBtn = getByRole("button", { name: "Collapse node" });
    expect(toggleBtn.getAttribute("type")).toBe("button");
    expect(toggleBtn.getAttribute("aria-expanded")).toBe("true");
    expect(getByText("P")).toBeTruthy();

    await fireEvent.click(toggleBtn);
    expect(onnodeSelected).not.toHaveBeenCalled();
    expect(queryByText("P")).toBeNull();
    expect(getByRole("button", { name: "Expand node" }).getAttribute("aria-expanded")).toBe("false");

    await fireEvent.click(getByText("Document").closest("button"));
    expect(onnodeSelected).toHaveBeenCalledWith(tree);
  });

  it("renders read-only page, MCID and findings indicators safely as plain text", () => {
    const mcidTree = {
      id: "obj:10:0@StructTreeRoot/K[0]",
      rawType: "MCR",
      kind: "marked_content_reference",
      pageIndex: 1,
      mcid: 4,
      findings: ["MCR references missing page MCID"],
      children: [],
    };
    const { container, getByText } = render(TagTreeExplorer, {
      props: { node: mcidTree, isRoot: true, onnodeSelected: vi.fn() },
    });
    expect(getByText("p.2")).toBeTruthy();
    expect(getByText("MCID 4")).toBeTruthy();
    expect(getByText("(1 finding)")).toBeTruthy();
    expect(container.querySelector('[draggable="true"]')).toBeNull();
  });
});
