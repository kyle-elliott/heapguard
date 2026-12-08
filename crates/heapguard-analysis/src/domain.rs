//! The abstract interpretation of collection calls: the domains, the lowered body, and the
//! interpreter that refines the allocation of each call.

mod collection;
mod interpret;
mod interval;
mod ir;

pub use collection::{AbstractValue, AbstractVec, CollectionEffectOutcome, CowState};
pub use interpret::{interpret_body, interpret_cfg};
pub use interval::{Interval, LenCapRelation};
pub use ir::{
    AbstractEnv, BinArithOp, CfgInterpretOutput, LocalId, LocalOrConst, MiniBlock, MiniBlockId,
    MiniCfg, MiniMirBody, MiniOp,
};
