//! The abstract interpretation of collection calls: the domains, the lowered body, and the
//! interpreter that refines the allocation of each call.

mod collection;
mod dense_cfg;
mod interpret;
mod interval;
mod ir;
mod symbolic;

pub use collection::{AbstractValue, AbstractVec, CollectionEffectOutcome, CowState};
pub use dense_cfg::DenseCfg;
pub use interpret::{capacity_refinement, interpret_cfg};
pub use interval::{Interval, LenCapRelation};
pub use ir::{
    AbstractEnv, BinArithOp, CfgInterpretOutput, LocalId, LocalOrConst, MiniBlock, MiniBlockId,
    MiniCfg, MiniOp,
};
use symbolic::SymFact;
pub use symbolic::{SpareCapacity, SymKind};
