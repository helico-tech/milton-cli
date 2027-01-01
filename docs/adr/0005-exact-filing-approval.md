# Keep filing approval separate from the plan

A rule can suggest a category, but only Milton computes the moves and records a plan whose ID identifies its exact revision. Record approval separately, only when an explicit caller names that ID and the inputs still match, so neither the rule nor a later edit to a plan can carry approval to different moves. The local CLI does not authenticate the caller; this decision leaves identity to whoever controls access to the command and private store.
