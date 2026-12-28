import { mutateElement, create } from "@fixture/element";

export const actionFrame = register({
  name: "frame",
  perform: (element) => {
    return mutateElement(create());
  },
});
