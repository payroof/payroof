// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.39;

import {DepositFactory} from "../src/DepositFactory.sol";

interface VmScript {
    function startBroadcast() external;
    function stopBroadcast() external;
}

/// Deploys the factory through the deterministic deployment proxy, so it has the same address on every chain, and
/// equal terms give a merchant the same deposit addresses everywhere. Running it again changes nothing.
contract Deploy {
    bool public constant IS_SCRIPT = true;
    VmScript private constant VM = VmScript(address(uint160(uint256(keccak256("hevm cheat code")))));
    /// https://github.com/Arachnid/deterministic-deployment-proxy
    address private constant PROXY = 0x4e59b44847b379578588920cA78FbF26c0B4956C;
    bytes32 private constant PROXY_CODE_HASH = 0x2fa86add0aed31f33a762c9d88e807c475bd51d0f52bd0955754b2608f7e4989;
    bytes32 private constant SALT = keccak256("payroof.factory.v1");

    error ProxyMissing();
    error ProxyMismatch();
    error FactoryMismatch();
    error DeploymentFailed();

    function factoryAddress() public pure returns (address) {
        bytes32 codeHash = keccak256(type(DepositFactory).creationCode);
        return address(uint160(uint256(keccak256(abi.encodePacked(bytes1(0xff), PROXY, SALT, codeHash)))));
    }

    function run() external returns (address factory) {
        factory = factoryAddress();
        if (factory.code.length == 0) {
            if (PROXY.code.length == 0) revert ProxyMissing();
            if (PROXY.codehash != PROXY_CODE_HASH) revert ProxyMismatch();
            VM.startBroadcast();
            (bool ok,) = PROXY.call(bytes.concat(SALT, type(DepositFactory).creationCode));
            VM.stopBroadcast();
            if (!ok) revert DeploymentFailed();
        }
        // Existing deployments must satisfy exactly the same check as new ones.
        if (factory.codehash != keccak256(type(DepositFactory).runtimeCode)) revert FactoryMismatch();
    }
}
