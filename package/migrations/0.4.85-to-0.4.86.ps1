#Requires -Version 5.1
# Migration 0.4.85 -> 0.4.86
#
# Issue #16 - canonical Pydantic -> JSON Schema -> TypeScript protocol.
#
# The runtime's SQLAlchemy metadata creates the additive sessions/messages
# tables when an existing workspace first opens under 0.4.86.
param()
Write-Host '[OK] Migration 0.4.85-to-0.4.86 applied.'
