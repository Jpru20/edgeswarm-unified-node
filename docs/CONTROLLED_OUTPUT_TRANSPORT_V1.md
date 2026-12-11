# Controlled output transport — development only

The existing controlled transport can now sign the exact serialized original result envelope without rewriting output, runtime telemetry or the existing result signature. Task/model/device identity and raw hash are checked; a result with a different legacy durable attempt protocol is refused until compatibility is reviewed. The new routes are /v1/node/control/result and /v1/node/control/stream-frame. A separate bounded result body limit is a development transport limit, not a token budget. The node only accepts a receipt matching the original signed lease/event/digest/execution/sequence. A received result is explicitly not a verified answer; a stream admission receipt explicitly says not published.

The existing production execution loop, verifier/settlement pipeline and actual realtime subscriber/session isolation still require integration. Legacy releases remain untouched; new controlled routes are not deployed.
