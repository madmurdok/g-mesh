import { connect } from "./db/connection.js";
import { helpers } from "./util";
import { z } from "zod";

export function start(): number {
  return connect() + helpers.length;
}
