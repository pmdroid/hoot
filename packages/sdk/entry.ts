import { register } from "./index";
import plugin from "hoot:plugin";

declare const HOOT_PLUGIN_ID: string;
register(plugin, HOOT_PLUGIN_ID);
