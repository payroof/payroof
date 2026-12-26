// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.39;

import {DepositFactory} from "../src/DepositFactory.sol";
import {Deploy} from "../script/Deploy.s.sol";
import {Vectors} from "../script/Vectors.s.sol";
import {Vm} from "./Mocks.sol";

contract DeploymentTest {
    Vm private constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
    address private constant PROXY = 0x4e59b44847b379578588920cA78FbF26c0B4956C;

    function testOnlyKnownProxyCanDeploy() public {
        Deploy deploy = new Deploy();
        VM.etch(PROXY, "");
        VM.expectRevert(Deploy.ProxyMissing.selector);
        deploy.run();
        VM.etch(PROXY, hex"00");
        VM.expectRevert(Deploy.ProxyMismatch.selector);
        deploy.run();
    }

    function testExistingFactoryMustMatchExactly() public {
        Deploy deploy = new Deploy();
        address expected = deploy.factoryAddress();
        VM.etch(expected, hex"00");
        VM.expectRevert(Deploy.FactoryMismatch.selector);
        deploy.run();
        VM.etch(expected, type(DepositFactory).runtimeCode);
        require(deploy.run() == expected, "valid existing deployment");
    }
}

contract SharedFilesTest {
    Vm private constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));

    /// The Rust implementations of Payroof and Wallet check the same files.
    function testSharedFilesAreCurrent() public {
        Vectors vectors = new Vectors();
        require(_same(VM.readFile("vectors.json"), vectors.vectors()), "vectors.json is stale");
        require(_same(VM.readFile("deposit.creation.hex"), vectors.creationCode()), "deposit.creation.hex is stale");
        require(
            _same(VM.readFile("factory.creation.hex"), vectors.factoryCreationCode()), "factory.creation.hex is stale"
        );
        require(_same(VM.readFile("factory.runtime.hex"), vectors.factoryRuntimeCode()), "factory.runtime.hex is stale");
    }

    function _same(string memory a, string memory b) private pure returns (bool) {
        return keccak256(bytes(a)) == keccak256(bytes(b));
    }
}
