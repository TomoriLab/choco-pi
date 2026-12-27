import { createProtocol8Backend, type Protocol8BackendMethods } from "../protocol8-backend.ts";
import { macosHelper } from "./helper.ts";

export const macosBackend: Protocol8BackendMethods = createProtocol8Backend({
  helper: macosHelper,
});
