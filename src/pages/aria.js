// Inside the pinned driver's ARIA JSON renderer, before it serializes children.
// The accessible role alone cannot distinguish a password from an ordinary textbox.
if (publicOptions.mode === "ai") {
  const element = ariaNodeElement(ariaNode);
  if (element) {
    const nativeField = element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement;
    const editor = nativeField || element.isContentEditable ||
      ["textbox", "searchbox", "spinbutton", "combobox", "slider"].includes(node.role);
    if (editor) {
      if (element.readOnly === true || element.getAttribute("aria-readonly") === "true") node.readOnly = true;
      // Match both human labels and form identifiers, including numbered OTP fields.
      const secret = /pass(?:word|code|phrase)|one[\s_-]*time[\s_-]*(?:code|pin)|(?:verification|security|auth(?:entication|enticator)?|login|sms)[\s_-]*(?:code|pin|token)|(?:^|[^a-z])(?:totp|otp|2fa|mfa|pin|cvv|cvc)(?:code|input|field|token|$|[^a-z])|cc-(?:number|csc)/i;
      const sensitive = element.type === "password" || secret.test(ariaNode.name) ||
        ["autocomplete", "name", "id", "placeholder", "aria-label", "title"].some(attribute => secret.test(element.getAttribute(attribute) || ""));
      if (sensitive) {
        node.redacted = true;
        if (nativeField && element.value && node.name?.includes(element.value)) delete node.name;
        delete node.placeholder;
        return node;
      }
      // Retain whitespace, including textarea line breaks, before ARIA normalization.
      if (nativeField && !["file", "checkbox", "radio", "button", "submit", "reset", "image", "hidden"].includes(element.type)) {
        node.value = element.value;
        return node;
      }
      if (element.hasAttribute("aria-valuetext") || element.hasAttribute("aria-valuenow"))
        node.value = element.getAttribute("aria-valuetext") || element.getAttribute("aria-valuenow") || "";
    }
    if (ariaNode.checked === false && node.role !== "option") node.checked = false;
    // The live picker state is distinct from the last committed option.
    if (element instanceof HTMLSelectElement && !element.multiple && element.size <= 1)
      node.expanded = element.matches(":open");
    else if (ariaNode.expanded === false) node.expanded = false;
  }
  if (publicOptions.depth) {
    const nested = ariaNode.children.length > 1 || typeof ariaNode.children[0] === "object";
    if (depth >= publicOptions.depth && nested) node.depthLimited = true;
    if (node.role === "iframe" && depth + 1 >= publicOptions.depth) node.depthLimited = true;
  }
}
