---
package: warehouse
version: 1.0.0
authority: urn:example:warehouse
imports:
  model:
    authority: urn:bdp:rc7:5999b9c0cebb08d29e7e9b880f86b759bc4b0afd0c618e287f5fbe02abd33c39:model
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
