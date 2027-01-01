---
package: warehouse
version: 1.0.0
authority: urn:example:warehouse
imports:
  model:
    authority: urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:model
    version: 0.2.3
beadTypes:
  Bin:
    refines: model.Bead
    properties:
      rack:
        type: string
      capacity:
        type: model.integer
        optional: true
---
# Bin
