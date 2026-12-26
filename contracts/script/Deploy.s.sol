// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.34;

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
    bytes32 private constant SALT = keccak256("payroof.factory.v1");

    error ProxyMissing();
    error DeploymentFailed();

    function factoryAddress() public pure returns (address) {
        bytes32 codeHash = keccak256(type(DepositFactory).creationCode);
        return address(uint160(uint256(keccak256(abi.encodePacked(bytes1(0xff), PROXY, SALT, codeHash)))));
    }

    function run() external returns (address factory) {
        factory = factoryAddress();
        if (factory.code.length != 0) return factory;
        if (PROXY.code.length == 0) revert ProxyMissing();
        VM.startBroadcast();
        (bool ok,) = PROXY.call(bytes.concat(SALT, type(DepositFactory).creationCode));
        VM.stopBroadcast();
        if (!ok || factory.code.length == 0) revert DeploymentFailed();
    }
}
