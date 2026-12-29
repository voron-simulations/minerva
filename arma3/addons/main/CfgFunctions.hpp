// The outer tag is ADDON (minerva_main), not the bare "minerva" prefix:
// Arma's CfgFunctions registers <tag>_fnc_<name>, ignoring the component
// nesting, so the tag must equal what FUNC() computes (PREFIX_COMPONENT)
// for `call FUNC(x)` to resolve to the function actually registered here.
class CfgFunctions {
    class ADDON {
        class COMPONENT {
            PATHTO_FNC(call);
            PATHTO_FNC(pushGroup);
            PATHTO_FNC(pushLocations);
            PATHTO_FNC(reportHealth);
            PATHTO_FNC(vehicleOwner);
            PATHTO_FNC(hasLivingMember);
            PATHTO_FNC(schedulePush);
            PATHTO_FNC(requestGroupPush);
            PATHTO_FNC(onCallback);
            PATHTO_FNC(executeCommand);
            PATHTO_FNC(clearOrders);
            PATHTO_FNC(startRoute);
            PATHTO_FNC(beginRoute);
            PATHTO_FNC(targetPosition);
            PATHTO_FNC(followGroup);
            PATHTO_FNC(updateSupports);
            PATHTO_FNC(updateRouteWatches);
            PATHTO_FNC(stepRouteWatch);
            PATHTO_FNC(kickFollower);
            PATHTO_FNC(diagStart);
            PATHTO_FNC(diagSpend);
            PATHTO_FNC(diagTick);
            PATHTO_FNC(diagTracked);
            PATHTO_FNC(diagCommand);
            PATHTO_FNC(diagKill);
            PATHTO_FNC(diagGroup);
        };
    };
};
